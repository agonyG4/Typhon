use super::*;
use crate::presentation_animation::{
    AnimationCurve, AnimationTime, EasingCurve, PresentationFrameSnapshot,
    PresentationGeometryMutation, PresentationGroupOpacity, PresentationOpacity,
    PresentationOpacityMutation, PresentationOpacityTransitionEvidence, PresentationRect,
    PresentationTransactionRequest,
};
use crate::render_backend::buffer::{
    BufferIdAllocator, BufferSize, CommittedSurfaceBuffer, DmabufBufferHandle, DmabufPlane,
    DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};
use crate::wm::{
    LayoutMembership, WindowManagementState, WorkspaceId, WorkspaceLocation, WorkspaceSwitchOutcome,
};
use crate::xwayland::xwm::{
    X11DecorationHints, X11FrameExtents, X11Geometry, X11MetadataDelta, X11MotifDecorationHint,
    X11PublishedState, X11StackMode, X11WindowSnapshot, X11WindowType, X11WindowTypes,
};
use crate::xwayland::{X11WindowHandle, XwaylandGeneration};
use std::fs::File;
use std::num::NonZeroU64;
use std::time::Duration;

pub(super) fn x11_snapshot(
    generation: XwaylandGeneration,
    xid: u32,
    surface_id: u32,
) -> X11WindowSnapshot {
    X11WindowSnapshot {
        handle: X11WindowHandle::new(generation, xid),
        surface_id,
        kind: DesktopWindowKind::Managed,
        window_types: X11WindowTypes::default(),
        decoration_hints: Default::default(),
        override_redirect: false,
        geometry: X11Geometry {
            x: 10,
            y: 20,
            width: 800,
            height: 600,
        },
        metadata: WindowMetadata {
            app_id: Some("TyphonApp".into()),
            title: Some("Typhon Window".into()),
            pid: Some(42),
        },
        constraints: WindowConstraints::default(),
        state: X11PublishedState::default(),
        transient_for: None,
        supports_delete: true,
        supports_take_focus: true,
        accepts_input: Some(true),
        window_role: None,
        startup_id: None,
        user_time: None,
        urgency: false,
        supports_sync_request: false,
        sync_counter: None,
    }
}

pub(super) fn insert_x11(state: &mut CompositorState, snapshot: X11WindowSnapshot) -> WindowId {
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot))
        .expect("X11 window");
    id
}

// A compositor allocates distinct buffer identities across its lifetime.
fn next_x11_test_buffer_identity() -> crate::render_backend::buffer::BufferIdentity {
    static IDS: std::sync::LazyLock<std::sync::Mutex<BufferIdAllocator>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(BufferIdAllocator::default()));
    IDS.lock()
        .expect("test buffer allocator")
        .allocate()
        .expect("test buffer identity")
}

pub(super) fn x11_scanout_surface(
    surface_id: u32,
    width: u32,
    height: u32,
    placement: SurfacePlacement,
    format: DrmFormat,
) -> RenderableSurface {
    let identity = next_x11_test_buffer_identity();
    let size = BufferSize::new(width, height).expect("XWayland test buffer size");
    let buffer = CommittedSurfaceBuffer::dmabuf_handle(
        identity,
        DmabufBufferHandle::new(
            size,
            format,
            vec![DmabufPlane::new(
                File::open("/dev/null").expect("dmabuf test fd").into(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: 0,
                    stride: width.saturating_mul(4),
                    modifier: DrmModifier::LINEAR,
                },
            )],
        )
        .expect("XWayland test dmabuf"),
    );
    RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id,
        x: 0,
        y: 0,
        width,
        height,
        placement,
        render_backend: SurfaceRenderBackend::Xwayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer,
        viewport_source: Some(
            ViewportSourceRect::new(0.0, 0.0, f64::from(width), f64::from(height))
                .expect("identity viewport source"),
        ),
        viewport_destination: Some(size),
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        damage: RenderableSurfaceDamage::full(),
    }
}

pub(super) fn x11_shm_surface(
    surface_id: u32,
    width: u32,
    height: u32,
    placement: SurfacePlacement,
) -> RenderableSurface {
    let mut surface =
        x11_scanout_surface(surface_id, width, height, placement, DrmFormat::Xrgb8888);
    let identity = next_x11_test_buffer_identity();
    let size = BufferSize::new(width, height).expect("XWayland test SHM buffer size");
    surface.buffer = CommittedSurfaceBuffer::shm_snapshot(
        identity,
        size,
        vec![0xff00_0000; (width * height) as usize],
    );
    surface
}

fn install_x11_visual_tree(
    state: &mut CompositorState,
    root: RenderableSurface,
    children: impl IntoIterator<Item = RenderableSurface>,
    snapshot: X11WindowSnapshot,
) {
    let root_surface_id = root.surface_id;
    insert_x11(state, snapshot);
    // Synthetic renderables bypass wl_subsurface commit publication. Install
    // the same authoritative topology that a real client would publish.
    state.store_surface_placement(root_surface_id, root.placement);
    state.append_renderable_surface(root);
    for child in children {
        state.store_surface_placement(child.surface_id, child.placement);
        state.append_renderable_surface(child);
    }
    state
        .surface_presentation_generations
        .insert(root_surface_id, 1);
    let surface_ids = state
        .renderable_surfaces
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>();
    for surface_id in surface_ids {
        state.surface_presentation_generations.insert(surface_id, 1);
    }
    state.rebuild_active_scene_view();
}

pub(super) fn x11_output_snapshot(
    generation: XwaylandGeneration,
    xid: u32,
    surface_id: u32,
) -> X11WindowSnapshot {
    x11_output_snapshot_for_size(generation, xid, surface_id, 1280, 800)
}

fn x11_output_snapshot_for_size(
    generation: XwaylandGeneration,
    xid: u32,
    surface_id: u32,
    output_width: u32,
    output_height: u32,
) -> X11WindowSnapshot {
    let mut snapshot = x11_snapshot(generation, xid, surface_id);
    snapshot.geometry = X11Geometry {
        x: 0,
        y: 0,
        width: output_width,
        height: output_height,
    };
    snapshot.decoration_hints.motif = X11MotifDecorationHint::Undecorated;
    snapshot
}

pub(super) fn install_x11_scanout_surface(
    state: &mut CompositorState,
    surface: RenderableSurface,
    snapshot: X11WindowSnapshot,
) {
    let surface_id = surface.surface_id;
    insert_x11(state, snapshot);
    state.append_renderable_surface(surface);
    state.surface_presentation_generations.insert(surface_id, 1);
    state.rebuild_active_scene_view();
}

#[test]
fn window_id_is_nonzero_monotonic_and_not_reused() {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first id");
    let second = state.allocate_window_id().expect("second id");
    assert!(first.get() != 0);
    assert!(second > first);
    assert_ne!(first, second);
}

#[test]
fn xdg_toplevel_creation_builds_one_role_and_one_desktop_window() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    let window = DesktopWindow::new_xdg(id, 41);
    state.insert_desktop_window(window).expect("insert window");
    assert_eq!(state.desktop_windows.len(), 1);
    assert_eq!(state.window_by_root_surface.get(&41), Some(&id));
    assert_eq!(
        state.window(id).expect("window").management,
        Some(crate::wm::WindowManagementState::new(
            crate::wm::WorkspaceLocation::Regular(crate::wm::WorkspaceId::new(1).unwrap()),
        ))
    );
    assert_eq!(
        state
            .window(id)
            .expect("window")
            .management
            .expect("management")
            .layout(),
        LayoutMembership::Floating
    );
}

#[test]
fn managed_x11_toplevel_joins_the_active_workspace_as_floating() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 200, 201));

    let management = state
        .window(id)
        .expect("window")
        .management
        .expect("managed X11 window has management state");
    assert_eq!(management.regular_workspace().unwrap().get(), 1);
    assert_eq!(management.layout(), LayoutMembership::Floating);
}

#[test]
fn xwayland_borderless_xrgb_window_is_a_direct_scanout_candidate_without_fullscreen() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(3).expect("generation"));
    let surface = x11_scanout_surface(
        301,
        output_width,
        output_height,
        SurfacePlacement::absolute_root_at(0, 0),
        DrmFormat::Xrgb8888,
    );
    install_x11_scanout_surface(
        &mut state,
        surface,
        x11_output_snapshot_for_size(generation, 301, 301, output_width, output_height),
    );

    assert!(!state.fullscreen_render_plan_metrics().fullscreen_active);
    let analysis = state.direct_scanout_scene_analysis();
    assert!(analysis.blockers.is_empty(), "{:#?}", analysis.blockers);
    assert!(analysis.candidate.is_some());
}

#[test]
fn canonical_opacity_blocks_an_opaque_direct_scanout_candidate() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(34).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            341,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Xrgb8888,
        ),
        x11_output_snapshot_for_size(generation, 341, 341, output_width, output_height),
    );
    let window_id = state.window_id_for_surface(341).expect("scanout window");
    state
        .window_mut(window_id)
        .expect("scanout window")
        .set_canonical_opacity(PresentationOpacity::new(0.5).expect("half opacity"));

    let analysis = state.direct_scanout_scene_analysis();
    assert_eq!(
        analysis.coverage.opacity,
        crate::compositor::PresentationCoverageOpacity::OpaqueRgb8888,
        "source coverage proof remains independent from presentation opacity"
    );
    assert!(analysis.candidate.is_none());
    assert!(
        analysis
            .blockers
            .reasons()
            .contains(&DirectScanoutSceneRejection::PresentationOpacity)
    );
}

#[test]
fn direct_scanout_opacity_recovers_only_after_opaque_frame_is_physically_presented() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(36).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            361,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Xrgb8888,
        ),
        x11_output_snapshot_for_size(generation, 361, 361, output_width, output_height),
    );
    let window_id = state.window_id_for_surface(361).expect("scanout window");
    state.layout_animation_epoch = Some(AnimationTime::from_nanos(0));
    state.presentation_animator.set_enabled(true);
    state
        .set_window_canonical_opacity(
            window_id,
            PresentationOpacity::new(0.5).expect("half opacity"),
            None,
        )
        .expect("set initial canonical opacity");

    let output_id = state.ensure_native_output_id().expect("output identity");
    let surfaces = state.native_frame_renderable_surfaces();
    let targets = state.native_frame_presentation_targets(surfaces.as_ref());
    let initial_sample = state.presentation_scene_sample_for_targets_at_with_source(
        AnimationTime::from_nanos(0),
        PresentationSampleTimeSource::ZeroFallback,
        &targets,
    );
    assert_eq!(initial_sample.output_id, output_id);
    let initial_snapshot = PresentationFrameSnapshot::from_sample_with_presented_windows(
        &initial_sample,
        state.presented_window_geometries_for_targets(&initial_sample, &targets),
    );
    state.publish_presented_presentation(1, &initial_snapshot);

    state
        .set_window_canonical_opacity(
            window_id,
            PresentationOpacity::OPAQUE,
            Some(AnimationCurve::easing(
                Duration::from_millis(10),
                EasingCurve::Linear,
            )),
        )
        .expect("start opaque recovery transition");
    assert!(
        state
            .direct_scanout_scene_blockers()
            .reasons()
            .contains(&DirectScanoutSceneRejection::PresentationOpacity)
    );

    let settled_sample = state.presentation_scene_sample_for_targets_at_with_source(
        AnimationTime::from_nanos(20_000_000),
        PresentationSampleTimeSource::ZeroFallback,
        &targets,
    );
    assert!(settled_sample.opacities.iter().any(|opacity| {
        opacity.root_surface_id == 361
            && opacity
                .transition
                .is_some_and(|transition| transition.mathematically_settled)
    }));
    assert!(
        state
            .direct_scanout_scene_blockers()
            .reasons()
            .contains(&DirectScanoutSceneRejection::PresentationOpacity)
    );

    let settled_snapshot = PresentationFrameSnapshot::from_sample_with_presented_windows(
        &settled_sample,
        state.presented_window_geometries_for_targets(&settled_sample, &targets),
    );
    state.publish_presented_presentation(2, &settled_snapshot);
    assert!(!state.presentation_animation_has_pending_visible());
    assert!(
        state
            .direct_scanout_scene_blockers()
            .reasons()
            .iter()
            .all(|reason| *reason != DirectScanoutSceneRejection::PresentationOpacity)
    );
    assert!(state.direct_scanout_scene_candidate().is_ok());
}

#[test]
fn xwayland_xbgr_window_is_an_opaque_direct_scanout_candidate() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(4).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            302,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Xbgr8888,
        ),
        x11_output_snapshot_for_size(generation, 302, 302, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();
    assert!(analysis.blockers.is_empty(), "{:#?}", analysis.blockers);
    assert_eq!(
        analysis.coverage.opacity,
        crate::compositor::PresentationCoverageOpacity::OpaqueRgb8888
    );
    assert_eq!(
        analysis
            .candidate
            .as_ref()
            .map(|candidate| candidate.buffer.format()),
        Some(DrmFormat::Xbgr8888)
    );
}

#[test]
fn xwayland_shm_root_with_xrgb_child_uses_child_as_scanout_source() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(30).expect("generation"));
    let root = x11_shm_surface(
        330,
        output_width,
        output_height,
        SurfacePlacement::absolute_root_at(0, 0),
    );
    let child = x11_scanout_surface(
        331,
        output_width,
        output_height,
        SurfacePlacement::subsurface(330, 0, 0),
        DrmFormat::Xrgb8888,
    );
    let root_buffer_id = root.buffer_identity().id();
    let child_buffer_id = child.buffer_identity().id();
    install_x11_visual_tree(
        &mut state,
        root,
        [child],
        x11_output_snapshot_for_size(generation, 330, 330, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();

    assert_eq!(
        analysis
            .candidate
            .as_ref()
            .map(|candidate| (candidate.root_surface_id, candidate.surface_id)),
        Some((330, 331))
    );
    let candidate = analysis.candidate.expect("child source candidate");
    assert_eq!(candidate.buffer_identity.id(), child_buffer_id);
    assert_ne!(candidate.buffer_identity.id(), root_buffer_id);
    assert_eq!(candidate.buffer.format(), DrmFormat::Xrgb8888);
}

#[test]
fn opaque_10bit_child_covers_shm_root_for_direct_scanout() {
    for fourcc in [*b"XR30", *b"XB30"] {
        let mut state = CompositorState::new(None);
        let width = state.output_size.width;
        let height = state.output_size.height;
        let generation = XwaylandGeneration::new(NonZeroU64::new(30).unwrap());
        let format = DrmFormat::from_fourcc(u32::from_le_bytes(fourcc));
        let root = x11_shm_surface(330, width, height, SurfacePlacement::absolute_root_at(0, 0));
        let child = x11_scanout_surface(331, width, height, SurfacePlacement::subsurface(330, 0, 0), format);
        let child_id = child.buffer_identity().id();
        install_x11_visual_tree(
            &mut state, root, [child],
            x11_output_snapshot_for_size(generation, 330, 330, width, height),
        );
        let analysis = state.direct_scanout_scene_analysis();
        assert_eq!(analysis.coverage.opacity, crate::compositor::PresentationCoverageOpacity::OpaqueRgb2101010);
        let candidate = analysis.candidate.expect("opaque 10-bit child candidate");
        assert_eq!((candidate.root_surface_id, candidate.surface_id), (330, 331));
        assert_eq!(candidate.buffer_identity.id(), child_id);
        assert_eq!(candidate.buffer.format(), format);
    }
}

#[test]
fn xwayland_surface_above_child_source_has_a_precise_scene_blocker() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(31).expect("generation"));
    let root = x11_shm_surface(
        332,
        output_width,
        output_height,
        SurfacePlacement::absolute_root_at(0, 0),
    );
    let child = x11_scanout_surface(
        333,
        output_width,
        output_height,
        SurfacePlacement::subsurface(332, 0, 0),
        DrmFormat::Xrgb8888,
    );
    let above = x11_shm_surface(334, 64, 64, SurfacePlacement::subsurface(332, 0, 0));
    install_x11_visual_tree(
        &mut state,
        root,
        [child, above],
        x11_output_snapshot_for_size(generation, 332, 332, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();

    assert!(analysis.candidate.is_none());
    assert!(
        analysis
            .blockers
            .reasons()
            .iter()
            .any(|reason| reason.as_str() == "owner_tree_content_above_source")
    );
}

#[test]
fn xwayland_surface_behind_or_outside_child_source_does_not_block_scanout() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(32).expect("generation"));
    let root = x11_shm_surface(
        335,
        output_width,
        output_height,
        SurfacePlacement::absolute_root_at(0, 0),
    );
    let child = x11_scanout_surface(
        336,
        output_width,
        output_height,
        SurfacePlacement::subsurface(335, 0, 0),
        DrmFormat::Xrgb8888,
    );
    let outside = x11_shm_surface(337, 64, 64, SurfacePlacement::subsurface(335, 2_000, 0));
    install_x11_visual_tree(
        &mut state,
        root,
        [child, outside],
        x11_output_snapshot_for_size(generation, 335, 335, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();

    assert_eq!(
        analysis
            .candidate
            .as_ref()
            .map(|candidate| (candidate.root_surface_id, candidate.surface_id)),
        Some((335, 336))
    );
}

#[test]
fn xwayland_root_painted_above_child_remains_the_conservative_source() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(33).expect("generation"));
    let root = x11_shm_surface(
        338,
        output_width,
        output_height,
        SurfacePlacement::absolute_root_at(0, 0),
    );
    let child = x11_scanout_surface(
        339,
        output_width,
        output_height,
        SurfacePlacement::subsurface(338, 0, 0),
        DrmFormat::Xrgb8888,
    );
    insert_x11(
        &mut state,
        x11_output_snapshot_for_size(generation, 338, 338, output_width, output_height),
    );
    state.append_renderable_surface(child);
    state.append_renderable_surface(root);
    for surface_id in state
        .renderable_surfaces
        .iter()
        .map(|surface| surface.surface_id)
        .collect::<Vec<_>>()
    {
        state.surface_presentation_generations.insert(surface_id, 1);
    }
    state.rebuild_active_scene_view();

    let analysis = state.direct_scanout_scene_analysis();

    assert!(analysis.candidate.is_none());
    assert_eq!(
        analysis
            .coverage
            .covering_application_group
            .as_ref()
            .and_then(|group| group.covering_surface.as_ref())
            .map(|surface| surface.surface_id),
        Some(338)
    );
    assert!(
        analysis
            .blockers
            .reasons()
            .contains(&DirectScanoutSceneRejection::NonDmabuf)
    );
}

#[test]
fn xwayland_visible_ssd_blocks_direct_scanout() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(4).expect("generation"));
    let mut snapshot =
        x11_output_snapshot_for_size(generation, 302, 302, output_width, output_height);
    snapshot.decoration_hints.motif = X11MotifDecorationHint::Unspecified;
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            302,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Xrgb8888,
        ),
        snapshot,
    );

    let analysis = state.direct_scanout_scene_analysis();
    assert!(
        analysis
            .coverage
            .visible_content_above
            .contains(&PresentationCoverageContent {
                root_surface_id: 302,
                kind: PresentationCoverageContentKind::ServerSideDecoration,
            })
    );
    assert!(
        analysis
            .blockers
            .reasons()
            .contains(&DirectScanoutSceneRejection::ServerSideDecorationVisible)
    );
    assert!(analysis.candidate.is_none());
}

#[test]
fn xwayland_render_target_content_above_blocks_direct_scanout() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(5).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            303,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Xrgb8888,
        ),
        x11_output_snapshot_for_size(generation, 303, 303, output_width, output_height),
    );
    let mut above = x11_scanout_surface(
        304,
        40,
        40,
        SurfacePlacement::absolute_root_at(-40, 0),
        DrmFormat::Xrgb8888,
    );
    above.render_target_size = Some(BufferSize::new(200, 40).expect("render target size"));
    install_x11_scanout_surface(&mut state, above, {
        let mut snapshot = x11_snapshot(generation, 304, 304);
        snapshot.geometry = X11Geometry {
            x: -40,
            y: 0,
            width: 40,
            height: 40,
        };
        snapshot.decoration_hints.motif = X11MotifDecorationHint::Undecorated;
        snapshot
    });

    let analysis = state.direct_scanout_scene_analysis();
    assert!(
        analysis
            .coverage
            .visible_content_above
            .contains(&PresentationCoverageContent {
                root_surface_id: 304,
                kind: PresentationCoverageContentKind::Application,
            })
    );
    assert!(
        analysis
            .blockers
            .reasons()
            .contains(&DirectScanoutSceneRejection::ApplicationContentAbove)
    );
    assert!(analysis.candidate.is_none());
}

#[test]
fn xwayland_non_xrgb_dmabuf_does_not_qualify_for_direct_scanout() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(6).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            305,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Argb8888,
        ),
        x11_output_snapshot_for_size(generation, 305, 305, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();
    assert!(
        analysis
            .blockers
            .reasons()
            .contains(&DirectScanoutSceneRejection::FormatNotProvenOpaque)
    );
    assert!(analysis.candidate.is_none());
}

#[test]
fn xwayland_unknown_dmabuf_format_has_unknown_opacity() {
    let mut state = CompositorState::new(None);
    let output_width = state.output_size.width;
    let output_height = state.output_size.height;
    let generation = XwaylandGeneration::new(NonZeroU64::new(7).expect("generation"));
    install_x11_scanout_surface(
        &mut state,
        x11_scanout_surface(
            306,
            output_width,
            output_height,
            SurfacePlacement::absolute_root_at(0, 0),
            DrmFormat::Other(0xfeed_beef),
        ),
        x11_output_snapshot_for_size(generation, 306, 306, output_width, output_height),
    );

    let analysis = state.direct_scanout_scene_analysis();
    assert_eq!(
        analysis.coverage.opacity,
        PresentationCoverageOpacity::Unknown
    );
    assert!(analysis.candidate.is_none());
}

#[test]
fn admitted_x11_window_preserves_decoration_hints_without_changing_management() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(2).expect("generation"));
    let mut snapshot = x11_snapshot(generation, 201, 202);
    snapshot.decoration_hints = X11DecorationHints {
        motif: X11MotifDecorationHint::Undecorated,
        gtk_frame_extents: Some(X11FrameExtents {
            left: 1,
            right: 2,
            top: 3,
            bottom: 4,
        }),
    };
    let expected_hints = snapshot.decoration_hints.clone();
    let expected_types = snapshot.window_types.clone();
    let id = insert_x11(&mut state, snapshot);
    let window = state.window(id).expect("window");

    assert_eq!(window.x11_decoration_hints, expected_hints);
    assert_eq!(window.kind, DesktopWindowKind::Managed);
    assert!(window.management.is_some());
    assert_eq!(window.x11_window_types, expected_types);
}

#[test]
fn restoring_a_tiled_x11_window_uses_the_layout_plan_instead_of_floating_geometry() {
    let mut state = CompositorState::new(None);
    let snapshot = x11_snapshot(
        XwaylandGeneration::new(NonZeroU64::new(9).expect("generation")),
        253,
        253,
    );
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot))
        .expect("window");
    state.focused_window_id = Some(id);
    let floating = WindowGeometry::new(SurfacePlacement::absolute_root_at(37, 49), 640, 480);
    state.install_x11_visual_geometry(253, floating);

    assert!(state.toggle_focused_window_layout());
    let location = state
        .window(id)
        .expect("window")
        .management
        .expect("management")
        .location();
    let expected = state
        .tiled_layout
        .calculate(
            location,
            state.layout_root_rect(),
            &[crate::wm::layout::LayoutWindowSnapshot::new(id)],
        )
        .expect("layout plan")
        .target_for_window(id)
        .expect("tiled target");
    let expected = WindowGeometry::new(
        SurfacePlacement::absolute_root_at(expected.tile().x(), expected.tile().y()),
        expected.tile().width(),
        expected.tile().height(),
    );

    assert!(state.set_root_window_mode(253, ToplevelMode::Fullscreen));
    assert!(state.restore_normal_root_window(253));
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Normal
    );
    assert_eq!(
        state.current_visual_root_window_geometry(253),
        Some(expected)
    );
}

#[test]
fn workspace_visibility_keeps_inactive_window_mapped_and_unminimized() {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first window id");
    let second = state.allocate_window_id().expect("second window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(first, 401))
        .expect("first window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(second, 402))
        .expect("second window");
    let workspace_two = WorkspaceId::new(2).expect("workspace two");
    state.window_mut(second).expect("second window").management = Some(WindowManagementState::new(
        WorkspaceLocation::Regular(workspace_two),
    ));

    assert!(state.window_is_visible_in_active_scene(first));
    assert!(!state.window_is_visible_in_active_scene(second));
    assert!(
        !state
            .window(second)
            .expect("second window")
            .state
            .is_minimized()
    );
    assert_eq!(
        state.window(second).expect("second window").root_surface_id,
        402
    );

    assert_eq!(
        state.activate_workspace(workspace_two),
        WorkspaceSwitchOutcome::Changed {
            previous: WorkspaceId::new(1).unwrap(),
            current: workspace_two,
        }
    );
    assert!(!state.window_is_visible_in_active_scene(first));
    assert!(state.window_is_visible_in_active_scene(second));
}

#[test]
fn workspace_switch_advances_scene_generation_once_and_noop_does_not_advance() {
    let mut state = CompositorState::new(None);
    let workspace_two = WorkspaceId::new(2).unwrap();
    let before = state.scene_render_generation;

    assert!(matches!(
        state.activate_workspace(workspace_two),
        WorkspaceSwitchOutcome::Changed { .. }
    ));
    assert_eq!(state.scene_render_generation, before + 1);
    assert_eq!(
        state.render_generation_cause(),
        RenderGenerationCause::WorkspaceSwitch
    );

    let after_switch = state.scene_render_generation;
    assert_eq!(
        state.activate_workspace(workspace_two),
        WorkspaceSwitchOutcome::NoChange
    );
    assert_eq!(state.scene_render_generation, after_switch);
}

#[test]
fn moving_window_family_preserves_layout_and_keeps_active_workspace() {
    let mut state = CompositorState::new(None);
    let parent = state.allocate_window_id().expect("parent window id");
    let child = state.allocate_window_id().expect("child window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(parent, 411))
        .expect("parent window");
    let mut child_window = DesktopWindow::new_xdg(child, 412);
    child_window.relationships.parent = Some(parent);
    state
        .insert_desktop_window(child_window)
        .expect("child window");
    state.window_mut(parent).unwrap().management = Some(
        WindowManagementState::new(WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap()))
            .with_layout(LayoutMembership::Tiled),
    );
    state.window_mut(child).unwrap().management = Some(
        WindowManagementState::new(WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap()))
            .with_layout(LayoutMembership::Floating),
    );

    let workspace_two = WorkspaceId::new(2).unwrap();
    // Moving a focused transient must canonicalize to the top-level family
    // root before collecting descendants.
    assert!(state.move_window_family_to_workspace(child, workspace_two));
    assert_eq!(
        state.workspace_manager.active_workspace(),
        WorkspaceId::new(1).unwrap()
    );
    assert_eq!(
        state
            .window(parent)
            .unwrap()
            .management
            .unwrap()
            .regular_workspace(),
        Some(workspace_two)
    );
    assert_eq!(
        state
            .window(child)
            .unwrap()
            .management
            .unwrap()
            .regular_workspace(),
        Some(workspace_two)
    );
    assert_eq!(
        state.window(parent).unwrap().management.unwrap().layout(),
        LayoutMembership::Tiled
    );
    assert_eq!(
        state.window(child).unwrap().management.unwrap().layout(),
        LayoutMembership::Floating
    );
}

#[test]
fn moving_a_tiled_window_migrates_its_tree_to_the_destination_location() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 413))
        .expect("window");
    state.focused_window_id = Some(id);
    assert!(state.toggle_focused_window_layout());

    let source = WorkspaceLocation::Regular(WorkspaceId::new(1).expect("source workspace"));
    let destination = WorkspaceId::new(2).expect("destination workspace");
    assert!(state.move_window_family_to_workspace(id, destination));
    assert!(
        !state
            .tiled_layout
            .tree(source)
            .is_some_and(|tree| tree.contains_window(id))
    );
    assert!(
        state
            .tiled_layout
            .tree(WorkspaceLocation::Regular(destination))
            .is_some_and(|tree| tree.contains_window(id))
    );
    assert_eq!(
        state
            .window(id)
            .expect("window")
            .management
            .expect("management")
            .layout(),
        LayoutMembership::Tiled
    );
}

#[test]
fn removing_parent_preserves_child_workspace_membership() {
    let mut state = CompositorState::new(None);
    let parent = state.allocate_window_id().expect("parent window id");
    let child = state.allocate_window_id().expect("child window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(parent, 421))
        .expect("parent window");
    let mut child_window = DesktopWindow::new_xdg(child, 422);
    child_window.relationships.parent = Some(parent);
    state
        .insert_desktop_window(child_window)
        .expect("child window");
    let workspace_two = WorkspaceId::new(2).unwrap();
    state.window_mut(child).unwrap().management = Some(
        WindowManagementState::new(WorkspaceLocation::Regular(workspace_two))
            .with_layout(LayoutMembership::Tiled),
    );

    state.remove_desktop_window(parent).expect("removed parent");
    let child_window = state.window(child).expect("child remains");
    assert_eq!(child_window.relationships.parent, None);
    assert_eq!(
        child_window.management.unwrap().regular_workspace(),
        Some(workspace_two)
    );
    assert_eq!(
        child_window.management.unwrap().layout(),
        LayoutMembership::Tiled
    );
}

#[test]
fn auxiliary_x11_window_has_no_independent_workspace_membership() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut snapshot = x11_snapshot(generation, 202, 203);
    snapshot.kind = DesktopWindowKind::OverrideRedirect;
    let id = insert_x11(&mut state, snapshot);

    assert_eq!(state.window(id).expect("window").management, None);
}

#[test]
fn auxiliary_x11_scene_band_inherits_canonical_special_or_regular_owner() {
    let mut state = CompositorState::new(None);
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 204))
        .expect("special window");
    state
        .window_mut(special)
        .expect("special window")
        .management = Some(
        WindowManagementState::new(WorkspaceLocation::Special(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        ))
        .with_layout(LayoutMembership::Tiled),
    );
    let special_aux = insert_x11(
        &mut state,
        x11_snapshot(
            XwaylandGeneration::new(NonZeroU64::new(3).unwrap()),
            205,
            206,
        ),
    );
    state
        .window_mut(special_aux)
        .expect("special auxiliary")
        .relationships
        .parent = Some(special);

    let regular = state.allocate_window_id().expect("regular window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 207))
        .expect("regular window");
    let regular_aux = insert_x11(
        &mut state,
        x11_snapshot(
            XwaylandGeneration::new(NonZeroU64::new(4).unwrap()),
            208,
            209,
        ),
    );
    state
        .window_mut(regular_aux)
        .expect("regular auxiliary")
        .relationships
        .parent = Some(regular);

    assert_eq!(
        state.scene_work_owner_for_window(special_aux),
        SceneWorkOwner::Location(WorkspaceLocation::Special(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        ))
    );
    assert_eq!(
        state
            .renderable_root_stack_key(
                state
                    .window(special_aux)
                    .expect("special auxiliary")
                    .root_surface_id,
                0,
            )
            .0,
        4
    );
    assert_eq!(
        state
            .renderable_root_stack_key(
                state
                    .window(regular_aux)
                    .expect("regular auxiliary")
                    .root_surface_id,
                0,
            )
            .0,
        3
    );
}

#[test]
fn scene_work_index_migrates_auxiliary_owner_when_canonical_parent_changes() {
    let mut state = CompositorState::new(None);
    let regular = state.allocate_window_id().expect("regular window id");
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 214))
        .expect("regular window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 215))
        .expect("special window");
    state
        .window_mut(special)
        .expect("special window")
        .management = Some(WindowManagementState::new(WorkspaceLocation::Special(
        crate::wm::SpecialWorkspaceId::DEFAULT,
    )));
    let mut auxiliary_snapshot = x11_snapshot(
        XwaylandGeneration::new(NonZeroU64::new(5).unwrap()),
        216,
        217,
    );
    auxiliary_snapshot.kind = DesktopWindowKind::OverrideRedirect;
    let auxiliary = insert_x11(&mut state, auxiliary_snapshot);
    state
        .window_mut(auxiliary)
        .expect("auxiliary window")
        .relationships
        .parent = Some(regular);
    state.active_fifo_barriers.insert(
        217,
        ActiveFifoBarrier {
            surface_generation: 1,
            fifo_barrier_generation: FifoBarrierGeneration::new(1),
            commit_sequence: SurfaceCommitSequence::initial(),
            fallback_deadline_ns: u64::MAX,
        },
    );

    state.reconcile_workspace_inheritance();
    assert_eq!(
        state.scene_work_prepare_count(WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap(),)),
        1
    );
    assert_eq!(
        state.scene_work_prepare_count(WorkspaceLocation::Special(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        )),
        0
    );
    assert_eq!(state.window(auxiliary).unwrap().management, None);

    state
        .window_mut(auxiliary)
        .expect("auxiliary window")
        .relationships
        .parent = Some(special);
    state.reconcile_workspace_inheritance();

    assert_eq!(
        state.scene_work_prepare_count(WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap(),)),
        0
    );
    assert_eq!(
        state.scene_work_prepare_count(WorkspaceLocation::Special(
            crate::wm::SpecialWorkspaceId::DEFAULT,
        )),
        1
    );
    assert_eq!(state.window(auxiliary).unwrap().management, None);
}

#[test]
fn default_special_toggle_preserves_regular_selection_and_updates_scene() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 431))
        .expect("window");
    state.window_mut(id).expect("window").management = Some(WindowManagementState::new(
        WorkspaceLocation::Special(crate::wm::SpecialWorkspaceId::DEFAULT),
    ));
    let regular = state.active_workspace();
    let backend_commands_before = state.backend_commands.len();
    assert_eq!(
        state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT),
        crate::wm::SpecialWorkspaceToggleOutcome::Opened {
            id: crate::wm::SpecialWorkspaceId::DEFAULT,
        }
    );
    assert_eq!(state.active_workspace(), regular);
    assert!(state.active_scene_surfaces().is_empty());
    assert_eq!(state.backend_commands.len(), backend_commands_before);
    assert_eq!(
        state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT),
        crate::wm::SpecialWorkspaceToggleOutcome::Closed {
            id: crate::wm::SpecialWorkspaceId::DEFAULT,
        }
    );
    assert!(state.active_scene_surfaces().is_empty());
    assert_eq!(state.backend_commands.len(), backend_commands_before);
}

#[test]
fn focused_family_moves_between_special_and_current_regular_without_geometry_change() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 432))
        .expect("window");
    assert!(state.window(id).unwrap().is_workspace_managed());
    assert!(state.window(id).unwrap().management.is_some());
    state.focused_window_id = Some(id);
    assert_eq!(state.focused_window_id, Some(id));
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap())
    );
    let before_commands = state.backend_commands.len();

    assert!(
        state.move_focused_window_to_or_from_special_workspace(
            crate::wm::SpecialWorkspaceId::DEFAULT
        )
    );
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Special(crate::wm::SpecialWorkspaceId::DEFAULT)
    );
    assert_eq!(
        state.workspace_manager.visible_special_workspace(),
        None,
        "moving to Special is silent while the overlay is hidden"
    );
    assert_eq!(state.backend_commands.len(), before_commands);

    state
        .workspace_manager
        .toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
    state.focused_window_id = Some(id);
    assert!(
        state.move_focused_window_to_or_from_special_workspace(
            crate::wm::SpecialWorkspaceId::DEFAULT
        )
    );
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Regular(WorkspaceId::new(1).unwrap())
    );
}

fn insert_window_in_special(
    state: &mut CompositorState,
    root_surface_id: u32,
    special: crate::wm::SpecialWorkspaceId,
) -> WindowId {
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, root_surface_id))
        .expect("window");
    state.window_mut(id).expect("window").management = Some(WindowManagementState::new(
        WorkspaceLocation::Special(special),
    ));
    id
}

#[test]
fn numbered_special_toggle_switches_visibility_and_hides_departing_window() {
    let mut state = CompositorState::new(None);
    let first = crate::wm::SpecialWorkspaceId::DEFAULT;
    let second = crate::wm::SpecialWorkspaceId::new(2).expect("non-zero special workspace");
    let on_first = insert_window_in_special(&mut state, 441, first);
    let on_second = insert_window_in_special(&mut state, 442, second);

    assert_eq!(
        state.toggle_special_workspace(first),
        crate::wm::SpecialWorkspaceToggleOutcome::Opened { id: first }
    );
    assert!(state.window_is_visible_in_active_scene(on_first));
    assert!(!state.window_is_visible_in_active_scene(on_second));

    assert_eq!(
        state.toggle_special_workspace(second),
        crate::wm::SpecialWorkspaceToggleOutcome::Switched {
            previous: first,
            current: second,
        }
    );
    assert_eq!(
        state.workspace_manager.visible_special_workspace(),
        Some(second)
    );
    assert!(!state.window_is_visible_in_active_scene(on_first));
    assert!(state.window_is_visible_in_active_scene(on_second));

    assert_eq!(
        state.toggle_special_workspace(second),
        crate::wm::SpecialWorkspaceToggleOutcome::Closed { id: second }
    );
    assert_eq!(state.workspace_manager.visible_special_workspace(), None);
    assert!(!state.window_is_visible_in_active_scene(on_second));
}

#[test]
fn switching_workspace_from_a_visible_special_leaves_the_special() {
    let mut state = CompositorState::new(None);
    let special = crate::wm::SpecialWorkspaceId::DEFAULT;
    let in_special = insert_window_in_special(&mut state, 451, special);
    let current = state.active_workspace();
    let target = state
        .workspace_manager
        .workspaces()
        .find(|workspace| *workspace != current)
        .expect("a second workspace");

    state.toggle_special_workspace(special);
    assert!(state.switch_workspace_leaving_special(target));
    assert_eq!(state.workspace_manager.visible_special_workspace(), None);
    assert_eq!(state.active_workspace(), target);
    assert!(!state.window_is_visible_in_active_scene(in_special));

    // Pressing the current workspace's key inside the special only leaves it.
    state.toggle_special_workspace(special);
    assert!(state.switch_workspace_leaving_special(target));
    assert_eq!(state.workspace_manager.visible_special_workspace(), None);
    assert_eq!(state.active_workspace(), target);

    // Toggling the special again reopens it the way it was.
    assert_eq!(
        state.toggle_special_workspace(special),
        crate::wm::SpecialWorkspaceToggleOutcome::Opened { id: special }
    );
    assert!(state.window_is_visible_in_active_scene(in_special));
}

#[test]
fn focused_family_moves_between_numbered_specials_and_back_to_regular() {
    let mut state = CompositorState::new(None);
    let second = crate::wm::SpecialWorkspaceId::new(2).expect("non-zero special workspace");
    let third = crate::wm::SpecialWorkspaceId::new(3).expect("non-zero special workspace");
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 443))
        .expect("window");
    state.focused_window_id = Some(id);

    assert!(state.move_focused_window_to_or_from_special_workspace(second));
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Special(second)
    );
    assert!(!state.window_is_visible_in_active_scene(id));

    state.focused_window_id = Some(id);
    assert!(state.move_focused_window_to_or_from_special_workspace(third));
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Special(third)
    );

    state.focused_window_id = Some(id);
    assert!(state.move_focused_window_to_or_from_special_workspace(third));
    assert_eq!(
        state.window(id).unwrap().management.unwrap().location(),
        WorkspaceLocation::Regular(state.active_workspace())
    );
}

#[test]
fn moving_between_inactive_regular_workspaces_marks_presence_dirty() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 433))
        .expect("window");
    state.window_mut(id).expect("window").management = Some(WindowManagementState::new(
        WorkspaceLocation::Regular(WorkspaceId::new(2).unwrap()),
    ));
    state.workspace_presence_dirty = false;

    assert!(state.move_window_family_to_workspace(id, WorkspaceId::new(3).unwrap()));
    assert!(state.workspace_presence_dirty);
}

#[test]
fn moving_between_regular_and_special_marks_presence_dirty() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 434))
        .expect("window");
    state.focused_window_id = Some(id);
    state.workspace_presence_dirty = false;

    assert!(
        state.move_focused_window_to_or_from_special_workspace(
            crate::wm::SpecialWorkspaceId::DEFAULT
        )
    );
    assert!(state.workspace_presence_dirty);

    state.workspace_presence_dirty = false;
    state
        .workspace_manager
        .toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);
    state.focused_window_id = Some(id);
    assert!(
        state.move_focused_window_to_or_from_special_workspace(
            crate::wm::SpecialWorkspaceId::DEFAULT
        )
    );
    assert!(state.workspace_presence_dirty);
}

#[test]
fn metadata_only_x11_updates_do_not_dirty_workspace_presence() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(3).unwrap());
    let snapshot = x11_snapshot(generation, 241, 242);
    let handle = snapshot.handle;
    insert_x11(&mut state, snapshot);

    for delta in [
        X11MetadataDelta::Title(Some("new title".into())),
        X11MetadataDelta::AppId(Some("new.app".into())),
        X11MetadataDelta::Pid(Some(9001)),
        X11MetadataDelta::Constraints(WindowConstraints::default()),
    ] {
        state.workspace_presence_dirty = false;
        assert!(state.apply_x11_metadata_delta(handle, delta));
        assert!(!state.workspace_presence_dirty);
    }
}

#[test]
fn moving_x11_family_to_special_queues_typed_clear_workspace() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(2).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 240, 241));
    state.focused_window_id = Some(id);

    assert!(
        state.move_focused_window_to_or_from_special_workspace(
            crate::wm::SpecialWorkspaceId::DEFAULT
        )
    );
    assert!(matches!(
        state.backend_commands.last(),
        Some(crate::compositor::window_backend::WindowBackendCommand::ClearWorkspace {
            window
        }) if *window == id
    ));
}

#[test]
fn special_overlay_focus_wins_over_regular_application_focus() {
    let mut state = CompositorState::new(None);
    let regular = state.allocate_window_id().expect("regular window id");
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 451))
        .expect("regular window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 452))
        .expect("special window");
    state.window_mut(special).unwrap().management = Some(WindowManagementState::new(
        WorkspaceLocation::Special(crate::wm::SpecialWorkspaceId::DEFAULT),
    ));
    state.window_mut(regular).unwrap().last_focus_serial = 100;
    state.window_mut(special).unwrap().last_focus_serial = 1;
    state
        .workspace_manager
        .toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    assert_eq!(state.topmost_renderable_toplevel_window_id(), Some(special));
}

#[test]
fn closing_special_restores_the_best_visible_regular_focus_candidate() {
    let mut state = CompositorState::new(None);
    let regular = state.allocate_window_id().expect("regular window id");
    let special = state.allocate_window_id().expect("special window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 461))
        .expect("regular window");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(special, 462))
        .expect("special window");
    state.window_mut(special).unwrap().management = Some(WindowManagementState::new(
        WorkspaceLocation::Special(crate::wm::SpecialWorkspaceId::DEFAULT),
    ));
    state.focused_window_id = Some(special);
    state
        .workspace_manager
        .toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    let _ = state.toggle_special_workspace(crate::wm::SpecialWorkspaceId::DEFAULT);

    assert_eq!(state.topmost_renderable_toplevel_window_id(), Some(regular));
}

#[test]
fn surface_lookup_resolves_stable_window_identity() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 7))
        .expect("insert window");
    assert_eq!(state.window_id_for_surface(7), Some(id));
}

#[test]
fn metadata_updates_do_not_touch_backend_protocol_state() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 7))
        .expect("insert window");
    let backend = state.window(id).expect("window").backend;
    state.window_mut(id).expect("window").metadata.title = Some("Typhon".into());
    assert_eq!(state.window(id).expect("window").backend, backend);
}

#[test]
fn destroying_xdg_role_removes_window_and_reverse_index_atomically() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 7))
        .expect("insert window");
    assert!(state.remove_desktop_window(id).is_some());
    assert!(state.window(id).is_none());
    assert!(state.window_id_for_surface(7).is_none());
}

#[test]
fn logical_window_removal_cancels_mixed_presentation_properties_without_erasing_physical_evidence()
{
    let mut state = CompositorState::new(None);
    state.presentation_animator.set_enabled(true);
    let root_surface_id = 70;
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("insert window");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("WindowGroup scene node");
    let curve = AnimationCurve::easing(Duration::from_millis(10), EasingCurve::Linear);
    let transaction = state
        .presentation_animator
        .commit(PresentationTransactionRequest::mixed(
            AnimationTime::from_nanos(0),
            vec![PresentationGeometryMutation::new(
                scene_node_id,
                PresentationRect::new(0.0, 0.0, 100.0, 100.0).expect("geometry start"),
                PresentationRect::new(10.0, 10.0, 100.0, 100.0).expect("geometry target"),
                curve,
            )],
            vec![PresentationOpacityMutation::new(
                scene_node_id,
                PresentationOpacity::OPAQUE,
                PresentationOpacity::new(0.5).expect("opacity target"),
                curve,
            )],
        ))
        .expect("mixed presentation transaction");
    assert_eq!(transaction.members().len(), 2);
    assert_eq!(state.presentation_animator.active_count(), 2);
    assert_eq!(state.presentation_animator.transaction_count(), 1);

    let output_id = state.ensure_native_output_id().expect("output identity");
    let mut sample = PresentationSceneSample::empty_for_output(
        output_id,
        AnimationTime::from_nanos(1),
        PresentationSampleTimeSource::ZeroFallback,
    );
    sample
        .opacities
        .push(PresentationGroupOpacity::with_scene_node(
            scene_node_id,
            root_surface_id,
            PresentationOpacity::new(0.5).expect("presented opacity"),
            None,
        ));
    let frame_id = 91;
    state.publish_presented_presentation(frame_id, &sample.frame_snapshot());

    assert!(state.remove_desktop_window(window_id).is_some());
    assert_eq!(state.presentation_animator.active_count(), 0);
    assert_eq!(state.presentation_animator.transaction_count(), 0);
    assert!(!state.presentation_animator.has_track(scene_node_id));
    assert_eq!(state.presented_presentation_frame_id(), frame_id);
    assert!(
        state
            .presented_presentation
            .as_ref()
            .is_some_and(|presentation| presentation
                .opacities
                .iter()
                .any(|opacity| opacity.root_surface_id == root_surface_id))
    );
}

#[test]
fn logical_window_removal_cancels_opacity_only_track_and_transaction() {
    let mut state = CompositorState::new(None);
    state.presentation_animator.set_enabled(true);
    let root_surface_id = 71;
    let window_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("insert window");
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("WindowGroup scene node");
    state
        .presentation_animator
        .commit(PresentationTransactionRequest::opacity(
            AnimationTime::from_nanos(0),
            vec![PresentationOpacityMutation::new(
                scene_node_id,
                PresentationOpacity::OPAQUE,
                PresentationOpacity::new(0.5).expect("opacity target"),
                AnimationCurve::easing(Duration::from_millis(10), EasingCurve::Linear),
            )],
        ))
        .expect("opacity transaction");
    assert_eq!(state.presentation_animator.active_count(), 1);
    assert_eq!(state.presentation_animator.transaction_count(), 1);

    assert!(state.remove_desktop_window(window_id).is_some());
    assert!(!state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(state.presentation_animator.active_count(), 0);
    assert_eq!(state.presentation_animator.transaction_count(), 0);
}

#[test]
fn xwayland_backing_replacement_preserves_opacity_owner_revision_and_frame_evidence() {
    let mut state = CompositorState::new(None);
    state.presentation_animator.set_enabled(true);
    let generation = XwaylandGeneration::new(NonZeroU64::new(37).expect("generation"));
    let root_a = 371;
    let root_b = 372;
    let snapshot = x11_snapshot(generation, 3_701, root_a);
    let handle = snapshot.handle;
    let window_id = insert_x11(&mut state, snapshot);
    state
        .window_mut(window_id)
        .expect("XWayland window")
        .set_canonical_opacity(PresentationOpacity::new(0.5).expect("half opacity"));
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("WindowGroup scene node");
    state
        .presentation_animator
        .commit(PresentationTransactionRequest::opacity(
            AnimationTime::from_nanos(0),
            vec![PresentationOpacityMutation::new(
                scene_node_id,
                PresentationOpacity::new(0.5).expect("half opacity"),
                PresentationOpacity::new(0.0).expect("transparent target"),
                AnimationCurve::easing(Duration::from_millis(10), EasingCurve::Linear),
            )],
        ))
        .expect("opacity transition");
    let revision = state
        .presentation_animator
        .opacity_track_revision(scene_node_id)
        .expect("opacity revision");
    let transaction_id = state
        .presentation_animator
        .opacity_track_transaction(scene_node_id)
        .expect("opacity transaction");
    let sample_t1 = state
        .presentation_animator
        .sample_opacity_for_scene_node(scene_node_id, AnimationTime::from_nanos(5_000_000))
        .expect("opacity sample at T1")
        .0;
    let output_id = state.ensure_native_output_id().expect("output identity");
    let mut submitted = PresentationSceneSample::empty_for_output(
        output_id,
        AnimationTime::from_nanos(5_000_000),
        PresentationSampleTimeSource::ZeroFallback,
    );
    submitted
        .opacities
        .push(PresentationGroupOpacity::with_scene_node(
            scene_node_id,
            root_a,
            sample_t1,
            Some(PresentationOpacityTransitionEvidence {
                transaction_id,
                revision_id: revision,
                mathematically_settled: false,
            }),
        ));
    state.publish_presented_presentation(10, &submitted.frame_snapshot());

    assert_eq!(state.attach_x11_surface(handle, root_b), Ok(Some(root_a)));
    assert_eq!(
        state
            .window(window_id)
            .expect("XWayland window")
            .root_surface_id,
        root_b
    );
    assert_eq!(
        state
            .window(window_id)
            .expect("XWayland window")
            .canonical_opacity(),
        PresentationOpacity::new(0.5).expect("half opacity")
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_revision(scene_node_id),
        Some(revision)
    );
    assert_eq!(state.presented_presentation_frame_id(), 10);
    assert_eq!(state.presented_presentation_opacity(root_a), sample_t1);
    let submitted_opacity = &state
        .presented_presentation
        .as_ref()
        .expect("submitted presentation")
        .opacities[0];
    assert_eq!(
        submitted_opacity
            .transition
            .expect("submitted opacity evidence")
            .revision_id,
        revision
    );
    let sample_t2 = state
        .presentation_animator
        .sample_opacity_for_scene_node(scene_node_id, AnimationTime::from_nanos(6_000_000))
        .expect("opacity sample at T2")
        .0;
    assert!(
        sample_t2.get() < sample_t1.get(),
        "backing replacement must not restart the track"
    );
}

#[test]
fn zero_opacity_window_remains_input_eligible_and_does_not_reconfigure_geometry() {
    let mut state = CompositorState::new(None);
    let window_id = state.allocate_window_id().expect("window id");
    let root_surface_id = 381;
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window_id, root_surface_id))
        .expect("window");
    state.append_renderable_surface(x11_shm_surface(
        root_surface_id,
        64,
        64,
        SurfacePlacement::absolute_root_at(40, 50),
    ));
    state
        .surface_presentation_generations
        .insert(root_surface_id, 1);
    state.rebuild_active_scene_view();
    let before_frame = state.desktop_window_frame(window_id);
    let before_render_generation = state.scene_render_generation;
    let before_backend_commands = state.backend_commands.len();

    state
        .set_window_canonical_opacity(
            window_id,
            PresentationOpacity::new(0.0).expect("zero opacity"),
            None,
        )
        .expect("set zero opacity");

    assert_eq!(state.desktop_window_frame(window_id), before_frame);
    assert_eq!(state.backend_commands.len(), before_backend_commands);
    assert_eq!(state.scene_render_generation, before_render_generation + 1);
    assert!(
        state
            .presentation_input_point_for_root(root_surface_id, 45.0, 55.0)
            .is_some()
    );
}

#[test]
fn parent_relationship_uses_window_id_not_surface_id() {
    let mut state = CompositorState::new(None);
    let parent = state.allocate_window_id().expect("parent id");
    let child = state.allocate_window_id().expect("child id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(parent, 100))
        .expect("insert parent");
    let mut child_window = DesktopWindow::new_xdg(child, 200);
    child_window.relationships.parent = Some(parent);
    state
        .insert_desktop_window(child_window)
        .expect("insert child");
    assert_eq!(
        state.window(child).expect("child").relationships.parent,
        Some(parent)
    );
}

#[test]
fn failed_role_creation_leaves_no_partial_desktop_window() {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first id");
    let second = state.allocate_window_id().expect("second id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(first, 9))
        .expect("insert first");
    let result = state.insert_desktop_window(DesktopWindow::new_xdg(second, 9));
    assert_eq!(result, Err(DesktopWindowError::DuplicateRootSurface));
    assert!(state.window(second).is_none());
    assert_eq!(state.window_id_for_surface(9), Some(first));
}

#[test]
fn window_stacking_uses_stable_ids() {
    let mut state = CompositorState::new(None);
    let first = state.allocate_window_id().expect("first id");
    let second = state.allocate_window_id().expect("second id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(first, 10))
        .expect("insert first");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(second, 20))
        .expect("insert second");

    assert_eq!(state.window_stacking, vec![first, second]);
    assert!(state.raise_window_id(first));
    assert_eq!(state.window_stacking, vec![second, first]);
    assert_eq!(state.window(first).expect("first").root_surface_id, 10);
}

#[test]
fn normal_window_geometry_is_independent_of_stacking_order() {
    let mut state = CompositorState::new(None);
    let a = state.allocate_window_id().expect("A window id");
    let b = state.allocate_window_id().expect("B window id");
    let c = state.allocate_window_id().expect("C window id");
    for (window_id, surface_id) in [(a, 401), (b, 402), (c, 403)] {
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
            .expect("insert XDG window");
    }

    let placements = [401, 402, 403].map(|surface_id| state.surface_placement(surface_id));
    assert!(
        placements
            .iter()
            .all(|placement| placement.root_mode == crate::compositor::RootPlacementMode::Absolute)
    );
    assert_ne!(placements[0], placements[1]);
    assert_ne!(placements[1], placements[2]);

    let initial = [a, b, c].map(|id| state.desktop_window_frame(id).expect("frame"));
    assert!(state.raise_window_id(a));
    assert_eq!(state.window_stacking, vec![b, c, a]);
    assert_eq!(
        initial,
        [a, b, c].map(|id| state.desktop_window_frame(id).expect("frame"))
    );
    assert!(state.raise_window_id(b));
    assert_eq!(state.window_stacking, vec![c, a, b]);
    assert_eq!(
        initial,
        [a, b, c].map(|id| state.desktop_window_frame(id).expect("frame"))
    );

    for index in 0..100 {
        assert!(state.raise_window_id(if index % 2 == 0 { a } else { b }));
        assert_eq!(
            initial,
            [a, b, c].map(|id| state.desktop_window_frame(id).expect("frame"))
        );
    }
}

#[test]
fn closing_xdg_window_does_not_reflow_survivors_or_new_window_placement() {
    let mut state = CompositorState::new(None);
    let a = state.allocate_window_id().expect("A window id");
    let b = state.allocate_window_id().expect("B window id");
    let c = state.allocate_window_id().expect("C window id");
    for (window_id, surface_id) in [(a, 411), (b, 412), (c, 413)] {
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
            .expect("insert XDG window");
    }

    let a_before = state.desktop_window_frame(a).expect("A frame");
    let c_before = state.desktop_window_frame(c).expect("C frame");
    assert!(state.remove_desktop_window(b).is_some());
    assert_eq!(state.desktop_window_frame(a), Some(a_before));
    assert_eq!(state.desktop_window_frame(c), Some(c_before));

    let d = state.allocate_window_id().expect("D window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(d, 414))
        .expect("insert XDG D");
    assert_eq!(state.desktop_window_frame(a), Some(a_before));
    assert_eq!(state.desktop_window_frame(c), Some(c_before));
    assert_ne!(state.desktop_window_frame(d), Some(a_before));
    assert_ne!(state.desktop_window_frame(d), Some(c_before));
}

#[test]
fn repeated_xdg_creation_reuses_bounded_initial_placement() {
    let mut state = CompositorState::new(None);
    let usable = state.usable_output_geometry();
    let min_x = usable.x as i32;
    let min_y = usable.y as i32;
    let max_x = (usable.x + (usable.width - 800.0).max(0.0)) as i32;
    let max_y = (usable.y + (usable.height - 600.0).max(0.0)) as i32;
    let mut first_frame = None;
    let mut maximum_x = min_x;
    let mut maximum_y = min_y;

    for surface_id in 500..600 {
        let window_id = state.allocate_window_id().expect("window id");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(window_id, surface_id))
            .expect("insert XDG window");
        let frame = state.desktop_window_frame(window_id).expect("frame");
        assert!(frame.0 >= min_x && frame.0 <= max_x);
        assert!(frame.1 >= min_y && frame.1 <= max_y);
        assert!(i64::from(frame.0) + i64::from(frame.2) <= (usable.x + usable.width) as i64);
        assert!(i64::from(frame.1) + i64::from(frame.3) <= (usable.y + usable.height) as i64);
        maximum_x = maximum_x.max(frame.0);
        maximum_y = maximum_y.max(frame.1);
        if let Some(first_frame) = first_frame {
            assert_eq!(frame, first_frame, "released placement must be reusable");
        } else {
            first_frame = Some(frame);
        }
        assert!(state.remove_desktop_window(window_id).is_some());
    }

    assert!(maximum_x <= max_x);
    assert!(maximum_y <= max_y);
}

#[test]
fn ready_x11_event_creates_one_desktop_window() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 100, 50);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    assert_eq!(state.desktop_windows.len(), 1);
    assert_eq!(state.window_id_for_surface(50), Some(id));
    assert_eq!(state.window_id_for_x11_handle(snapshot.handle), Some(id));
    assert_eq!(
        state.window(id).expect("window").metadata.title.as_deref(),
        Some("Typhon Window")
    );
}

#[test]
fn duplicate_ready_event_is_rejected_without_duplicate_window() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 101, 51);
    let first = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(first, snapshot.clone()))
        .expect("insert X11 window");
    let second = state.allocate_window_id().expect("window id");

    assert_eq!(
        state.insert_desktop_window(DesktopWindow::new_x11(second, snapshot)),
        Err(DesktopWindowError::DuplicateWindowId)
    );
    assert_eq!(state.desktop_windows.len(), 1);
}

#[test]
fn destroyed_x11_window_removes_surface_index_focus_and_interaction() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 102, 52);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    assert!(state.remove_desktop_window(id).is_some());
    assert!(state.window_id_for_surface(snapshot.surface_id).is_none());
    assert!(state.window_id_for_x11_handle(snapshot.handle).is_none());
    assert!(state.window_stacking.is_empty());
}

#[test]
fn old_generation_destroy_cannot_remove_new_generation_window() {
    let mut state = CompositorState::new(None);
    let old = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let new = XwaylandGeneration::new(NonZeroU64::new(2).unwrap());
    let old_snapshot = x11_snapshot(old, 103, 53);
    let new_snapshot = x11_snapshot(new, 103, 54);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, new_snapshot.clone()))
        .expect("insert new X11 window");

    assert!(
        state
            .window_id_for_x11_handle(old_snapshot.handle)
            .is_none()
    );
    assert!(state.window(id).is_some());
    assert_eq!(
        state.window_id_for_surface(new_snapshot.surface_id),
        Some(id)
    );
}

#[test]
fn x11_metadata_delta_updates_generic_metadata() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 104, 55);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    assert!(state.apply_x11_metadata_delta(
        snapshot.handle,
        crate::xwayland::xwm::X11MetadataDelta::Title(Some("Updated".into()))
    ));
    assert_eq!(
        state.window(id).expect("window").metadata.title.as_deref(),
        Some("Updated")
    );
}

#[test]
fn x11_kind_delta_reclassifies_existing_window_as_override_redirect() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 105, 56);
    let id = insert_x11(&mut state, snapshot.clone());

    state.workspace_presence_dirty = false;
    assert!(state.apply_x11_metadata_delta(
        snapshot.handle,
        X11MetadataDelta::Kind(DesktopWindowKind::OverrideRedirect)
    ));
    let window = state.window(id).expect("window");
    assert_eq!(window.kind, DesktopWindowKind::OverrideRedirect);
    assert_eq!(window.x11_role, Some(X11DesktopRole::OverrideRedirect));
    assert_eq!(window.management, None);
    assert!(state.x11_client_lists().0.is_empty());
    assert!(state.workspace_presence_dirty);

    state.workspace_presence_dirty = false;
    assert!(state.apply_x11_metadata_delta(
        snapshot.handle,
        X11MetadataDelta::Kind(DesktopWindowKind::Managed)
    ));
    assert!(state.workspace_presence_dirty);
}

#[test]
fn x11_client_lists_follow_identity_and_generic_stacking() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 107, 58);
    let second = x11_snapshot(generation, 108, 59);
    let mut popup = x11_snapshot(generation, 109, 60);
    popup.kind = DesktopWindowKind::OverrideRedirect;
    let first_id = state.allocate_window_id().expect("first window id");
    let popup_id = state.allocate_window_id().expect("popup window id");
    let second_id = state.allocate_window_id().expect("second window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(first_id, first.clone()))
        .expect("insert first X11 window");
    state
        .insert_desktop_window(DesktopWindow::new_x11(popup_id, popup))
        .expect("insert override-redirect X11 window");
    state
        .insert_desktop_window(DesktopWindow::new_x11(second_id, second.clone()))
        .expect("insert second X11 window");

    let (client_list, stacking) = state.x11_client_lists();
    assert_eq!(client_list, vec![first.handle, second.handle]);
    assert_eq!(stacking, vec![first.handle, second.handle]);

    assert!(state.raise_window_id(first_id));
    let (_, stacking) = state.x11_client_lists();
    assert_eq!(stacking, vec![second.handle, first.handle]);
}

#[test]
fn popup_menu_is_rendered_but_not_a_desktop_client() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 201, 201);
    let parent_id = insert_x11(&mut state, parent.clone());
    let mut popup = x11_snapshot(generation, 202, 202);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    popup.transient_for = Some(parent.handle);
    let popup_id = insert_x11(&mut state, popup.clone());

    assert_eq!(
        state.window(popup_id).unwrap().x11_role,
        Some(X11DesktopRole::AuxiliaryPopup)
    );
    assert_eq!(state.x11_client_lists().0, vec![parent.handle]);
    assert_eq!(
        state.focus_desktop_window(popup_id, WindowFocusReason::ShellActivation),
        WindowFocusOutcome::Unavailable
    );
    assert!(state.x11_focus_request_allowed(parent.handle));
    assert!(state.window(parent_id).unwrap().is_normal_x11_role());
}

#[test]
fn unsupported_leading_window_type_does_not_hide_popup_semantics() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 211, 211);
    insert_x11(&mut state, parent.clone());
    let mut popup = x11_snapshot(generation, 212, 212);
    popup.window_types = X11WindowTypes::new(vec![
        X11WindowType::Other(0xfeed_beef),
        X11WindowType::PopupMenu,
    ]);
    popup.transient_for = Some(parent.handle);
    let popup_id = insert_x11(&mut state, popup);

    assert_eq!(
        state.window(popup_id).unwrap().x11_role,
        Some(X11DesktopRole::AuxiliaryPopup)
    );
    assert_eq!(
        state.focus_desktop_window(popup_id, WindowFocusReason::ShellActivation),
        WindowFocusOutcome::Unavailable
    );
    assert_eq!(state.x11_client_lists().0, vec![parent.handle]);
}

#[test]
fn normal_x11_windows_use_compositor_placement_but_popups_keep_client_position() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 213, 213);
    let second = x11_snapshot(generation, 214, 214);
    let first_id = insert_x11(&mut state, first.clone());
    let second_id = insert_x11(&mut state, second.clone());

    assert_eq!(
        state.window(first_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::CompositorManaged)
    );
    assert_eq!(
        state.window(second_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::CompositorManaged)
    );
    assert_eq!(
        state.surface_placement(first.surface_id),
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
    assert_eq!(
        state.surface_placement(second.surface_id).root_mode,
        crate::compositor::RootPlacementMode::Absolute
    );
    assert_ne!(
        state.surface_placement(second.surface_id),
        state.surface_placement(first.surface_id)
    );

    let mut popup = x11_snapshot(generation, 215, 215);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    popup.transient_for = Some(first.handle);
    let popup_id = insert_x11(&mut state, popup.clone());
    assert!(state.set_x11_geometry(popup.handle, popup.geometry));
    assert_eq!(
        state.window(popup_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::ClientPositioned)
    );
    assert_eq!(
        state.surface_placement(popup.surface_id),
        SurfacePlacement::absolute_root_at(popup.geometry.x, popup.geometry.y)
    );
}

#[test]
fn normal_x11_windows_have_distinct_stable_absolute_frame_geometry() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 219, 219);
    let second = x11_snapshot(generation, 220, 220);
    let first_id = insert_x11(&mut state, first.clone());
    let second_id = insert_x11(&mut state, second.clone());

    let first_frame = state.window(first_id).unwrap().x11_geometry.unwrap().frame;
    let second_frame = state.window(second_id).unwrap().x11_geometry.unwrap().frame;
    assert_eq!(
        first_frame.placement.root_mode,
        crate::compositor::RootPlacementMode::Absolute
    );
    assert_eq!(
        second_frame.placement.root_mode,
        crate::compositor::RootPlacementMode::Absolute
    );
    assert_ne!(first_frame.placement, second_frame.placement);
    assert_eq!(
        state.surface_placement(first.surface_id),
        first_frame.placement
    );
    assert_eq!(
        state.surface_placement(second.surface_id),
        second_frame.placement
    );

    assert!(state.raise_window_id(first_id));
    assert_eq!(
        state.window(first_id).unwrap().x11_geometry.unwrap().frame,
        first_frame
    );
    assert_eq!(
        state.window(second_id).unwrap().x11_geometry.unwrap().frame,
        second_frame
    );
}

#[test]
fn managed_x11_placement_avoids_existing_xdg_frames() {
    let mut state = CompositorState::new(None);
    let xdg_a = state.allocate_window_id().expect("xdg window id");
    let xdg_b = state.allocate_window_id().expect("xdg window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(xdg_a, 301))
        .expect("insert xdg A");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(xdg_b, 302))
        .expect("insert xdg B");

    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let x11 = x11_snapshot(generation, 303, 303);
    let x11_id = insert_x11(&mut state, x11.clone());
    let frame = state.window(x11_id).unwrap().x11_geometry.unwrap().frame;

    assert_ne!(
        frame.placement,
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
    assert_ne!(
        frame.placement,
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0
                + crate::compositor::render::SURFACE_CASCADE_STEP,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1
                + crate::compositor::render::SURFACE_CASCADE_STEP,
        )
    );
}

#[test]
fn managed_x11_placement_stays_visible_when_overlap_is_unavoidable() {
    let mut state = CompositorState::new(None);
    assert!(state.set_output_size(1_920, 1_080));
    let xdg = state.allocate_window_id().expect("xdg window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(xdg, 304))
        .expect("insert occupying xdg window");

    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut steam = x11_snapshot(generation, 305, 305);
    steam.geometry.width = 1_898;
    steam.geometry.height = 1_013;
    let steam_id = insert_x11(&mut state, steam);
    let frame = state.window(steam_id).unwrap().x11_geometry.unwrap().frame;
    let usable = state.usable_output_geometry();

    assert!(frame.placement.local_x >= usable.x as i32);
    assert!(frame.placement.local_y >= usable.y as i32);
    assert!(
        i64::from(frame.placement.local_x) + i64::from(frame.width)
            <= (usable.x + usable.width) as i64
    );
    assert!(
        i64::from(frame.placement.local_y) + i64::from(frame.height)
            <= (usable.y + usable.height) as i64
    );

    assert!(state.set_root_window_mode(305, ToplevelMode::Fullscreen));
    assert!(state.restore_normal_root_window(305));
    assert_eq!(state.surface_placement(305), frame.placement);
}

#[test]
fn managed_x11_placement_reuses_a_free_hole_not_an_occupied_slot() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let _first = insert_x11(&mut state, x11_snapshot(generation, 304, 304));
    let middle = insert_x11(&mut state, x11_snapshot(generation, 305, 305));
    let third = insert_x11(&mut state, x11_snapshot(generation, 306, 306));
    let third_frame = state.window(third).unwrap().x11_geometry.unwrap().frame;

    state.remove_desktop_window(middle);
    let fourth = insert_x11(&mut state, x11_snapshot(generation, 307, 307));
    let fourth_frame = state.window(fourth).unwrap().x11_geometry.unwrap().frame;

    assert_ne!(
        fourth_frame.placement, third_frame.placement,
        "new managed windows must not reuse a rectangle still occupied by a survivor"
    );
}

#[test]
fn dialog_remains_a_managed_client() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 203, 203);
    insert_x11(&mut state, parent.clone());
    let mut dialog = x11_snapshot(generation, 204, 204);
    dialog.window_types = X11WindowTypes::new(vec![X11WindowType::Dialog]);
    dialog.transient_for = Some(parent.handle);
    insert_x11(&mut state, dialog.clone());
    assert_eq!(
        state.x11_client_lists().0,
        vec![parent.handle, dialog.handle]
    );
    assert_eq!(state.window_stacking.len(), 2);
}

#[test]
fn generic_transient_is_parent_relative_floating() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 221, 221);
    insert_x11(&mut state, parent.clone());
    let mut transient = x11_snapshot(generation, 222, 222);
    transient.transient_for = Some(parent.handle);
    let transient_id = insert_x11(&mut state, transient.clone());

    assert_eq!(
        state.window(transient_id).unwrap().x11_role,
        Some(X11DesktopRole::Dialog)
    );
    assert_eq!(
        state.window(transient_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::ParentRelative)
    );
    assert_eq!(
        state.surface_placement(transient.surface_id),
        SurfacePlacement::absolute_root_at(transient.geometry.x, transient.geometry.y)
    );
}

#[test]
fn normal_type_with_transient_parent_is_parent_relative_floating() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 223, 223);
    insert_x11(&mut state, parent.clone());
    let mut transient = x11_snapshot(generation, 224, 224);
    transient.window_types = X11WindowTypes::new(vec![X11WindowType::Normal]);
    transient.transient_for = Some(parent.handle);
    let transient_id = insert_x11(&mut state, transient);

    assert_eq!(
        state.window(transient_id).unwrap().x11_role,
        Some(X11DesktopRole::Dialog)
    );
    assert_eq!(
        state.window(transient_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::ParentRelative)
    );
}

#[test]
fn dialog_without_transient_is_floating_before_parent_metadata_arrives() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut dialog = x11_snapshot(generation, 225, 225);
    dialog.window_types = X11WindowTypes::new(vec![X11WindowType::Dialog]);
    let dialog_id = insert_x11(&mut state, dialog);

    assert_eq!(
        state.window(dialog_id).unwrap().x11_role,
        Some(X11DesktopRole::Dialog)
    );
    assert_eq!(
        state.window(dialog_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::ParentRelative)
    );
}

#[test]
fn late_popup_to_toplevel_reclassification_migrates_to_managed_placement() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut popup = x11_snapshot(generation, 226, 226);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    popup.geometry.x = 300;
    popup.geometry.y = 400;
    let popup_id = insert_x11(&mut state, popup.clone());
    assert!(state.set_x11_geometry(popup.handle, popup.geometry));
    assert_eq!(
        state.surface_placement(popup.surface_id),
        SurfacePlacement::absolute_root_at(300, 400)
    );

    assert!(state.apply_x11_metadata_delta(
        popup.handle,
        X11MetadataDelta::WindowTypes(X11WindowTypes::new(vec![X11WindowType::Normal]))
    ));
    assert_eq!(
        state.window(popup_id).unwrap().x11_placement_policy,
        Some(X11PlacementPolicy::CompositorManaged)
    );
    assert_eq!(
        state.surface_placement(popup.surface_id),
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
    let frame = state.window(popup_id).unwrap().x11_geometry.unwrap().frame;
    assert_eq!(
        state.window(popup_id).unwrap().x11_materialized_client_rect,
        crate::presentation_animation::PresentationRect::new(
            f64::from(frame.placement.local_x),
            f64::from(frame.placement.local_y),
            f64::from(frame.width),
            f64::from(frame.height),
        ),
        "placement-policy migration must refresh materialized X11 geometry"
    );
}

#[test]
fn transient_family_raise_preserves_parent_below_child() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 205, 205);
    let parent_id = insert_x11(&mut state, parent.clone());
    let unrelated = insert_x11(&mut state, x11_snapshot(generation, 206, 206));
    let mut popup = x11_snapshot(generation, 207, 207);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::Menu]);
    popup.transient_for = Some(parent.handle);
    let popup_id = insert_x11(&mut state, popup);

    assert!(state.raise_window_id(parent_id));
    assert_eq!(state.window_stacking, vec![unrelated, parent_id, popup_id]);
    assert!(state.raise_window_id(popup_id));
    assert_eq!(state.window_stacking, vec![unrelated, parent_id, popup_id]);
}

#[test]
fn raising_one_transient_sibling_does_not_raise_the_other_sibling() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 216, 216);
    let parent_id = insert_x11(&mut state, parent.clone());
    let mut first = x11_snapshot(generation, 217, 217);
    first.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    first.transient_for = Some(parent.handle);
    let first_id = insert_x11(&mut state, first);
    let mut second = x11_snapshot(generation, 218, 218);
    second.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    second.transient_for = Some(parent.handle);
    let second_id = insert_x11(&mut state, second);

    assert_eq!(state.window_stacking, vec![parent_id, first_id, second_id]);
    assert!(state.raise_window_id(first_id));
    assert_eq!(state.window_stacking, vec![parent_id, second_id, first_id]);
}

#[test]
fn popup_layer_stays_above_normal_window_when_normal_window_is_raised() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut popup = x11_snapshot(generation, 219, 219);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    let popup_id = insert_x11(&mut state, popup);
    let normal_id = insert_x11(&mut state, x11_snapshot(generation, 220, 220));

    assert_eq!(state.window_stacking, vec![normal_id, popup_id]);
    assert!(state.raise_window_id(normal_id));
    assert_eq!(state.window_stacking, vec![normal_id, popup_id]);
}

#[test]
fn x11_stack_request_moves_one_window_without_reordering_siblings() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 221, 221);
    let second = x11_snapshot(generation, 222, 222);
    let first_id = insert_x11(&mut state, first.clone());
    let second_id = insert_x11(&mut state, second.clone());

    assert!(state.apply_x11_stack_request(first.handle, Some(second.handle), X11StackMode::Above,));
    assert_eq!(state.window_stacking, vec![second_id, first_id]);
    assert!(!state.apply_x11_stack_request(first.handle, None, X11StackMode::Above,));
}

#[test]
fn raising_x11_window_queues_backend_restack() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 227, 227);
    let second = x11_snapshot(generation, 228, 228);
    let first_id = insert_x11(&mut state, first);
    let _second_id = insert_x11(&mut state, second);
    let _ = state.take_backend_commands();

    assert!(state.raise_window_id(first_id));
    assert!(state.take_backend_commands().iter().any(|command| matches!(
        command,
        crate::compositor::window_backend::WindowBackendCommand::RestackExact { windows }
            if windows.contains(&first_id)
    )));
}

#[test]
fn transient_child_cannot_be_stacked_below_parent() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 229, 229);
    let parent_id = insert_x11(&mut state, parent.clone());
    let mut child = x11_snapshot(generation, 230, 230);
    child.transient_for = Some(parent.handle);
    let child_id = insert_x11(&mut state, child.clone());

    let _ = state.apply_x11_stack_request(child.handle, Some(parent.handle), X11StackMode::Below);
    assert_eq!(state.window_stacking, vec![parent_id, child_id]);
}

#[test]
fn dynamic_transient_for_rebuilds_family_and_rejects_cycles() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 208, 208);
    let parent_id = insert_x11(&mut state, parent.clone());
    let child = x11_snapshot(generation, 209, 209);
    let child_id = insert_x11(&mut state, child.clone());
    assert!(state.apply_x11_metadata_delta(
        child.handle,
        X11MetadataDelta::TransientFor(Some(parent.handle))
    ));
    assert_eq!(
        state.window(child_id).unwrap().relationships.transient_for,
        Some(parent_id)
    );
    assert!(state.apply_x11_metadata_delta(
        parent.handle,
        X11MetadataDelta::TransientFor(Some(child.handle))
    ));
    assert_eq!(
        state.window(parent_id).unwrap().relationships.transient_for,
        None
    );
}

#[test]
fn dynamic_transient_for_reorders_child_above_parent_immediately() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 210, 210);
    let parent_id = insert_x11(&mut state, parent.clone());
    let child = x11_snapshot(generation, 211, 211);
    let child_id = insert_x11(&mut state, child.clone());
    state.window_stacking.reverse();

    assert!(state.apply_x11_metadata_delta(
        child.handle,
        X11MetadataDelta::TransientFor(Some(parent.handle))
    ));
    assert_eq!(state.window_stacking, vec![parent_id, child_id]);
}

#[test]
fn transient_reorder_anchors_at_highest_family_position() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 214, 214);
    let parent_id = insert_x11(&mut state, parent.clone());
    let unrelated_id = insert_x11(&mut state, x11_snapshot(generation, 215, 215));
    let child = x11_snapshot(generation, 216, 216);
    let child_id = insert_x11(&mut state, child.clone());
    state.window_stacking = vec![child_id, unrelated_id, parent_id];

    assert!(state.apply_x11_metadata_delta(
        child.handle,
        X11MetadataDelta::TransientFor(Some(parent.handle))
    ));
    assert_eq!(
        state.window_stacking,
        vec![unrelated_id, parent_id, child_id]
    );
}

#[test]
fn admitting_missing_transient_parent_reorders_existing_child() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 212, 212);
    let child_handle = X11WindowHandle::new(generation, 213);
    let mut child = x11_snapshot(generation, child_handle.xid(), 213);
    child.transient_for = Some(parent.handle);
    let child_id = insert_x11(&mut state, child);
    assert_eq!(state.window_stacking, vec![child_id]);

    let parent_id = insert_x11(&mut state, parent);
    assert_eq!(state.window_stacking, vec![parent_id, child_id]);
}

#[test]
fn background_x11_activation_request_is_denied() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let first = x11_snapshot(generation, 109, 60);
    let second = x11_snapshot(generation, 110, 61);
    let first_id = state.allocate_window_id().expect("first window id");
    let second_id = state.allocate_window_id().expect("second window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(first_id, first.clone()))
        .expect("insert first X11 window");
    state
        .insert_desktop_window(DesktopWindow::new_x11(second_id, second.clone()))
        .expect("insert second X11 window");
    state.focused_window_id = Some(first_id);

    assert!(!state.x11_focus_request_allowed(second.handle));
    assert!(state.x11_focus_request_allowed(first.handle));
}

#[test]
fn x11_fullscreen_uses_output_geometry_and_maximize_publishes_both_axes() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 111, 62);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    let maximized = state
        .apply_x11_state_request(
            snapshot.handle,
            crate::xwayland::xwm::X11StateRequest {
                action: crate::xwayland::xwm::X11StateAction::Add,
                first: Some(crate::xwayland::xwm::X11StateAtom::MaximizedHorizontal),
                second: Some(crate::xwayland::xwm::X11StateAtom::MaximizedVertical),
            },
        )
        .expect("maximized state");
    assert!(maximized.maximized);
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Maximized
    );
    assert_eq!(
        state.surface_placement(62),
        state
            .window_geometry_for_surface_mode(62, ToplevelMode::Maximized)
            .placement
    );

    let fullscreen = state
        .apply_x11_state_request(
            snapshot.handle,
            crate::xwayland::xwm::X11StateRequest {
                action: crate::xwayland::xwm::X11StateAction::Add,
                first: Some(crate::xwayland::xwm::X11StateAtom::Fullscreen),
                second: None,
            },
        )
        .expect("fullscreen state");
    assert!(fullscreen.fullscreen);
    assert_eq!(
        state.surface_placement(62),
        state.fullscreen_window_geometry().placement
    );
    let fullscreen_geometry = state.fullscreen_window_geometry();
    assert!(state.take_backend_commands().iter().any(|command| matches!(
        command,
        crate::compositor::window_backend::WindowBackendCommand::Configure {
            window,
            geometry,
            mode: ToplevelMode::Fullscreen,
            resizing: false,
            ..
        } if *window == id && *geometry == fullscreen_geometry
    )));
}

#[test]
fn x11_state_request_normalizes_maximize_axes_to_full_maximize() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 116, 67);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    let horizontal_only = state
        .apply_x11_state_request(
            snapshot.handle,
            crate::xwayland::xwm::X11StateRequest {
                action: crate::xwayland::xwm::X11StateAction::Add,
                first: Some(crate::xwayland::xwm::X11StateAtom::MaximizedHorizontal),
                second: None,
            },
        )
        .expect("horizontal-only maximize state");
    assert!(!horizontal_only.maximized);
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Normal
    );

    let maximized = state
        .apply_x11_state_request(
            snapshot.handle,
            crate::xwayland::xwm::X11StateRequest {
                action: crate::xwayland::xwm::X11StateAction::Add,
                first: Some(crate::xwayland::xwm::X11StateAtom::MaximizedHorizontal),
                second: Some(crate::xwayland::xwm::X11StateAtom::MaximizedVertical),
            },
        )
        .expect("fully maximized state");
    assert!(maximized.maximized);
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Maximized
    );

    let partial_after_remove = state
        .apply_x11_state_request(
            snapshot.handle,
            crate::xwayland::xwm::X11StateRequest {
                action: crate::xwayland::xwm::X11StateAction::Remove,
                first: Some(crate::xwayland::xwm::X11StateAtom::MaximizedHorizontal),
                second: None,
            },
        )
        .expect("partially removed maximize state");
    assert!(!partial_after_remove.maximized);
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Normal
    );
}

#[test]
fn pre_map_fullscreen_snapshot_enters_fullscreen_on_admission() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut snapshot = x11_snapshot(generation, 113, 64);
    snapshot.state.fullscreen = true;
    let id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(id)
        .expect("window group node");
    let target_geometry =
        state.window_geometry_for_surface_mode(snapshot.surface_id, ToplevelMode::Fullscreen);
    let target_rect = state
        .presentation_rect_for_geometry(snapshot.surface_id, target_geometry)
        .expect("fullscreen target rect");
    assert!(
        state
            .presented_window_geometry(snapshot.surface_id)
            .is_none()
    );

    assert!(state.apply_initial_x11_state(snapshot.handle, snapshot.state, snapshot.geometry));
    assert_eq!(
        state.fullscreen_presentation_owner(),
        Some(snapshot.surface_id)
    );
    assert!(
        !state
            .presentation_animator
            .has_geometry_track(scene_node_id),
        "an initial Fullscreen mode has no presented source and must not own geometry animation"
    );
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Fullscreen
    );
    assert_eq!(
        state
            .window(id)
            .expect("window")
            .x11_geometry
            .map(|geometry| geometry.frame),
        Some(target_geometry)
    );
    assert_eq!(
        state.surface_placement(snapshot.surface_id),
        target_geometry.placement
    );
    assert!(state.take_backend_commands().iter().any(|command| matches!(
        command,
        crate::compositor::window_backend::WindowBackendCommand::Configure {
            window,
            geometry,
            mode: ToplevelMode::Fullscreen,
            resizing: false,
            ..
        } if *window == id && *geometry == target_geometry
    )));
    assert!(state.maybe_begin_window_open_animation(snapshot.surface_id));
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(
        state
            .presentation_animator
            .sample_for_scene_node(scene_node_id, AnimationTime::from_nanos(u64::MAX))
            .expect("WindowOpen sample")
            .rect,
        target_rect
    );
    assert!(state.restore_normal_root_window(snapshot.surface_id));
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Normal
    );
    assert_eq!(
        state.surface_placement(snapshot.surface_id),
        SurfacePlacement::absolute_root_at(
            crate::compositor::render::FIRST_SURFACE_OFFSET.0,
            crate::compositor::render::FIRST_SURFACE_OFFSET.1,
        )
    );
    assert_eq!(
        state
            .window(id)
            .expect("restored X11 window")
            .x11_geometry
            .map(|geometry| geometry.frame),
        Some(WindowGeometry::new(
            SurfacePlacement::absolute_root_at(
                crate::compositor::render::FIRST_SURFACE_OFFSET.0,
                crate::compositor::render::FIRST_SURFACE_OFFSET.1,
            ),
            snapshot.geometry.width,
            snapshot.geometry.height,
        ))
    );
}

#[test]
fn unpresented_x11_mode_change_retargets_active_window_open_geometry() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 116, 67);
    let id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(id)
        .expect("window group node");
    let mut fullscreen_state = snapshot.state;
    fullscreen_state.fullscreen = true;
    let target_geometry =
        state.window_geometry_for_surface_mode(snapshot.surface_id, ToplevelMode::Fullscreen);

    assert!(state.maybe_begin_window_open_animation(snapshot.surface_id));
    let open_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("initial WindowOpen geometry transaction");
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(open_transaction)
    );
    assert!(
        state
            .presented_window_geometry(snapshot.surface_id)
            .is_none()
    );

    assert!(state.apply_x11_published_state(snapshot.handle, fullscreen_state));

    assert_eq!(
        state.window(id).expect("X11 window").state.mode(),
        ToplevelMode::Fullscreen
    );
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
    let retargeted_transaction = state
        .presentation_animator
        .track_transaction(scene_node_id)
        .expect("retargeted WindowOpen geometry transaction");
    assert_ne!(retargeted_transaction, open_transaction);
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(scene_node_id),
        Some(retargeted_transaction)
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_for_scene_node(scene_node_id, AnimationTime::from_nanos(u64::MAX))
            .expect("retargeted WindowOpen sample")
            .rect,
        state
            .presentation_rect_for_geometry(snapshot.surface_id, target_geometry)
            .expect("fullscreen target rect")
    );
}

#[test]
fn physically_presented_x11_mode_changes_keep_enter_and_exit_animations() {
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    for (xid, surface_id, mode, enter, exit) in [
        (
            117,
            68,
            ToplevelMode::Fullscreen,
            PresentationAnimationKind::FullscreenEnter,
            PresentationAnimationKind::FullscreenExit,
        ),
        (
            118,
            69,
            ToplevelMode::Maximized,
            PresentationAnimationKind::MaximizeEnter,
            PresentationAnimationKind::MaximizeExit,
        ),
    ] {
        let mut state = CompositorState::new(None);
        let snapshot = x11_snapshot(generation, xid, surface_id);
        let id = insert_x11(&mut state, snapshot.clone());
        let placement = state.surface_placement(surface_id);
        state.append_renderable_surface(x11_shm_surface(
            surface_id,
            snapshot.geometry.width,
            snapshot.geometry.height,
            placement,
        ));
        state.surface_presentation_generations.insert(surface_id, 1);
        state.rebuild_active_scene_view();
        state.presentation_animator.set_enabled(true);
        let scene_node_id = state
            .scene_node_id_for_window_group(id)
            .expect("window group node");
        let presented_rect = state
            .current_presentation_rect_for_root(surface_id)
            .expect("normal presentation rect");
        state.publish_presented_window_geometry(
            1,
            PresentedWindowGeometry::new(surface_id, presented_rect),
        );
        assert_eq!(
            state.mode_transition_presentation(surface_id),
            ModeTransitionPresentation::Presented
        );

        let mut published_state = snapshot.state;
        published_state.fullscreen = mode == ToplevelMode::Fullscreen;
        published_state.maximized = mode == ToplevelMode::Maximized;
        let enter_curve = state.animation_control.curve_for(enter);
        assert!(state.apply_x11_published_state(snapshot.handle, published_state));
        assert_eq!(
            state.presentation_animator.track_curve(scene_node_id),
            enter_curve
        );

        let exit_curve = state.animation_control.curve_for(exit);
        assert!(state.apply_x11_published_state(snapshot.handle, X11PublishedState::default()));
        assert_eq!(
            state.presentation_animator.track_curve(scene_node_id),
            exit_curve
        );
    }
}

#[test]
fn xwayland_presented_window_open_is_cancelled_by_late_maximize_when_policy_is_off() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset_with_maximized_policy(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
        false,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 3_511, 3_511);
    let window_id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");

    assert!(state.maybe_begin_window_open_animation(snapshot.surface_id));
    let open_geometry = state
        .presentation_animator
        .active_transaction_member(
            scene_node_id,
            crate::presentation_animation::PresentationPropertyKind::Geometry,
        )
        .expect("WindowOpen Geometry member");
    let started_at = state
        .presentation_animator
        .track_started_at_for_scene_node(scene_node_id)
        .expect("WindowOpen start time");
    let intermediate = state
        .presentation_animator
        .sample_for_scene_node(
            scene_node_id,
            AnimationTime::from_nanos(started_at.as_nanos() + 80_000_000),
        )
        .expect("intermediate WindowOpen sample");
    state.publish_presented_window_geometry(
        1,
        PresentedWindowGeometry::new(snapshot.surface_id, intermediate.rect),
    );
    assert!(
        state
            .presented_window_geometry(snapshot.surface_id)
            .is_some()
    );
    assert_eq!(
        state.presentation_animator.active_transaction_member(
            scene_node_id,
            crate::presentation_animation::PresentationPropertyKind::Geometry,
        ),
        Some(open_geometry)
    );
    let maximized_geometry =
        state.window_geometry_for_surface_mode(snapshot.surface_id, ToplevelMode::Maximized);
    let mut maximized_state = snapshot.state;
    maximized_state.maximized = true;

    assert!(state.apply_x11_published_state(snapshot.handle, maximized_state));

    assert_eq!(
        state.window(window_id).expect("X11 window").state.mode(),
        ToplevelMode::Maximized
    );
    assert_eq!(
        state.presentation_animator.track_curve(scene_node_id),
        None,
        "policy Off must use Immediate and must not install MaximizeEnter"
    );
    assert_eq!(
        state.presentation_animator.active_transaction_member(
            scene_node_id,
            crate::presentation_animation::PresentationPropertyKind::Geometry,
        ),
        None,
        "the exact WindowOpen Geometry member must be retired"
    );
    assert_eq!(
        state.current_visual_root_window_geometry(snapshot.surface_id),
        Some(maximized_geometry)
    );
}

#[test]
fn xwayland_detach_retires_window_open_presentation_members() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 3_513, 3_513);
    let window_id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    assert!(state.maybe_begin_window_open_animation(snapshot.surface_id));

    assert!(state.detach_x11_surface(snapshot.surface_id));

    assert!(
        !state
            .window_open_presentation_ownership
            .contains_key(&snapshot.surface_id)
    );
    assert!(!state.presentation_animator.has_track(scene_node_id));
    assert_eq!(state.presentation_animator.transaction_count(), 0);
}

#[test]
fn pre_map_maximized_snapshot_uses_usable_output_geometry() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut snapshot = x11_snapshot(generation, 114, 65);
    snapshot.state.maximized = true;
    snapshot.state.fullscreen = true;
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    assert!(state.apply_initial_x11_state(snapshot.handle, snapshot.state, snapshot.geometry));
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Fullscreen
    );

    let mut maximized_snapshot = snapshot;
    maximized_snapshot.handle = X11WindowHandle::new(generation, 115);
    maximized_snapshot.surface_id = 66;
    maximized_snapshot.state.fullscreen = false;
    let maximized_id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(
            maximized_id,
            maximized_snapshot.clone(),
        ))
        .expect("insert maximized X11 window");
    let maximized_placement = state.surface_placement(maximized_snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        maximized_snapshot.surface_id,
        maximized_snapshot.geometry.width,
        maximized_snapshot.geometry.height,
        maximized_placement,
    ));
    state
        .surface_presentation_generations
        .insert(maximized_snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let maximized_scene_node_id = state
        .scene_node_id_for_window_group(maximized_id)
        .expect("maximized window group node");
    let maximized_geometry = state
        .window_geometry_for_surface_mode(maximized_snapshot.surface_id, ToplevelMode::Maximized);
    assert!(state.apply_initial_x11_state(
        maximized_snapshot.handle,
        maximized_snapshot.state,
        maximized_snapshot.geometry
    ));
    assert_eq!(
        state
            .window(maximized_id)
            .expect("maximized X11 window")
            .state
            .mode(),
        ToplevelMode::Maximized
    );
    assert_eq!(
        state
            .window(maximized_id)
            .expect("maximized X11 window")
            .x11_geometry
            .map(|geometry| geometry.frame),
        Some(maximized_geometry)
    );
    assert_eq!(
        state.surface_placement(maximized_snapshot.surface_id),
        maximized_geometry.placement
    );
    assert!(
        !state
            .presentation_animator
            .has_geometry_track(maximized_scene_node_id),
        "an initial Maximized mode must not own a mode geometry track"
    );
    assert!(state.take_backend_commands().iter().any(|command| matches!(
        command,
        crate::compositor::window_backend::WindowBackendCommand::Configure {
            window,
            geometry,
            mode: ToplevelMode::Maximized,
            resizing: false,
            ..
        } if *window == maximized_id && *geometry == maximized_geometry
    )));
    let maximized_rect = state
        .presentation_rect_for_geometry(maximized_snapshot.surface_id, maximized_geometry)
        .expect("maximized target rect");
    assert!(state.maybe_begin_window_open_animation(maximized_snapshot.surface_id));
    assert!(
        state
            .presentation_animator
            .has_geometry_track(maximized_scene_node_id)
    );
    assert!(
        state
            .presentation_animator
            .has_opacity_track(maximized_scene_node_id)
    );
    assert_eq!(
        state
            .presentation_animator
            .opacity_track_transaction(maximized_scene_node_id),
        state
            .presentation_animator
            .track_transaction(maximized_scene_node_id)
    );
    assert_eq!(
        state
            .presentation_animator
            .sample_for_scene_node(maximized_scene_node_id, AnimationTime::from_nanos(u64::MAX),)
            .expect("WindowOpen sample")
            .rect,
        maximized_rect
    );
    assert!(state.restore_normal_root_window(maximized_snapshot.surface_id));
    assert_eq!(
        state
            .window(maximized_id)
            .expect("restored X11 window")
            .x11_geometry
            .map(|geometry| geometry.frame),
        Some(WindowGeometry::new(
            maximized_placement,
            maximized_snapshot.geometry.width,
            maximized_snapshot.geometry.height,
        ))
    );
}

#[test]
fn x11_resize_queues_a_typed_backend_command() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 112, 63);
    let surface_id = snapshot.surface_id;
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot))
        .expect("insert X11 window");

    let resize_epoch = ResizeInteractionId::new(17);
    let geometry = WindowGeometry::new(SurfacePlacement::root_at(30, 40), 1024, 768);
    assert!(state.preview_resize_root_window_to(
        surface_id,
        geometry.width,
        geometry.height,
        geometry.placement,
        ResizeEdges::BOTTOM_RIGHT,
        resize_epoch,
    ));
    state.queue_backend_configure(id, geometry, ToplevelMode::Normal, true);
    let latest = WindowGeometry::new(geometry.placement, 1100, 800);
    state.queue_backend_configure(id, latest, ToplevelMode::Normal, true);
    let commands = state.take_backend_commands();
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        commands[0],
        crate::compositor::window_backend::WindowBackendCommand::Configure {
            window,
            resizing: true,
            resize_epoch: Some(17),
            geometry,
            ..
        } if window == id && geometry == latest
    ));
    state.queue_backend_configure(id, geometry, ToplevelMode::Normal, true);
    state.queue_backend_finalize_resize(id, geometry, ToplevelMode::Normal);
    state.queue_backend_configure(id, latest, ToplevelMode::Normal, true);
    assert_eq!(
        state.take_backend_commands().len(),
        3,
        "finalize is an ordering barrier"
    );
}

#[test]
fn x11_frame_setter_materializes_cascaded_placement_before_publishing_geometry() {
    let mut state = CompositorState::new(None);
    for surface_id in [601_u32, 602] {
        let id = state.allocate_window_id().expect("XDG window id");
        state
            .insert_desktop_window(DesktopWindow::new_xdg(id, surface_id))
            .expect("insert XDG window");
        state.append_renderable_surface(x11_shm_surface(
            surface_id,
            64,
            64,
            SurfacePlacement::root(),
        ));
    }

    let snapshot = x11_snapshot(
        XwaylandGeneration::new(NonZeroU64::new(1).expect("generation")),
        603,
        603,
    );
    let window_id = insert_x11(&mut state, snapshot);
    state.append_renderable_surface(x11_shm_surface(
        603,
        800,
        600,
        SurfacePlacement::absolute_root_at(0, 0),
    ));
    state.rebuild_active_scene_view();

    let geometry = WindowGeometry::new(SurfacePlacement::root_at(7, 9), 800, 600);
    assert!(state.set_x11_frame_geometry(window_id, geometry));

    let expected = PresentationRect::new(143.0, 145.0, 800.0, 600.0).unwrap();
    let window = state.window(window_id).expect("managed X11 window");
    assert_eq!(window.x11_materialized_client_rect, Some(expected));
    assert_eq!(window.x11_geometry.expect("X11 geometry").client.x, 143);
    assert_eq!(window.x11_geometry.expect("X11 geometry").client.y, 145);
    assert_eq!(
        state.desktop_window_frame(window_id),
        Some((143, 145, 800, 600))
    );
}

#[test]
fn managed_x11_render_bounds_and_input_share_the_render_target_mapping() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(77).expect("generation"));
    let mut snapshot = x11_snapshot(generation, 770, 770);
    snapshot.geometry = X11Geometry {
        x: 200,
        y: 100,
        width: 800,
        height: 600,
    };
    let window_id = insert_x11(&mut state, snapshot);
    let expected = PresentationRect::new(200.0, 100.0, 800.0, 600.0).unwrap();
    let window = state.window_mut(window_id).expect("managed window");
    window.x11_materialized_client_rect = Some(expected);
    window.x11_geometry.as_mut().unwrap().frame =
        WindowGeometry::new(SurfacePlacement::root_at(7, 9), 800, 600);

    let mut surface = x11_shm_surface(770, 1920, 1080, SurfacePlacement::root_at(7, 9));
    surface.render_placement = Some(SurfacePlacement::absolute_root_at(200, 100));
    surface.render_target_size = Some(BufferSize::new(800, 600).unwrap());
    state.append_renderable_surface(surface);
    state.rebuild_active_scene_view();

    assert_eq!(
        state.current_presentation_rect_for_root(770),
        Some(expected),
        "managed X11 presentation uses the materialized XWM rectangle"
    );
    let surface = state
        .active_scene_surfaces()
        .iter()
        .find(|surface| surface.surface_id == 770)
        .expect("active backing surface");
    let assignment = state
        .active_scene_surface_render_assignments()
        .iter()
        .find(|assignment| assignment.target == SurfaceTargetRect::new(200, 100, 800, 600))
        .expect("render target matches managed presentation bounds");
    assert_eq!(
        render::surface_local_point_for_assignment(surface, assignment, 600.0, 400.0),
        Some((960.0, 540.0)),
        "the visual center maps to the backing surface's logical center"
    );
    assert_eq!(
        render::surface_local_point_for_assignment(surface, assignment, 1000.0, 400.0),
        None,
        "input outside the rendered managed-window target cannot hit the backing surface"
    );
}

#[test]
fn pending_xwayland_backend_commands_filter_out_xdg_only_work() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(3).expect("generation"));
    let x11_id = insert_x11(&mut state, x11_snapshot(generation, 401, 402));
    let xdg_id = state.allocate_window_id().expect("XDG window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(xdg_id, 403))
        .expect("XDG window");
    let _ = state.take_backend_commands();

    state.queue_backend_configure(
        xdg_id,
        WindowGeometry::new(SurfacePlacement::root_at(1, 2), 300, 200),
        ToplevelMode::Normal,
        false,
    );
    assert!(!state.has_pending_xwayland_backend_commands());

    state.queue_backend_configure(
        x11_id,
        WindowGeometry::new(SurfacePlacement::root_at(3, 4), 500, 400),
        ToplevelMode::Normal,
        true,
    );
    assert!(state.has_pending_xwayland_backend_commands());

    let _ = state.take_backend_commands();
    assert!(!state.has_pending_xwayland_backend_commands());
}

#[test]
fn override_redirect_window_is_excluded_from_normal_window_cycle() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut snapshot = x11_snapshot(generation, 105, 56);
    snapshot.kind = DesktopWindowKind::OverrideRedirect;
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot))
        .expect("insert override-redirect window");

    assert_eq!(
        state.window(id).expect("window").kind,
        DesktopWindowKind::OverrideRedirect
    );
    assert!(!state.window(id).expect("window").state.is_minimized());
}

#[test]
fn x11_configure_request_is_filtered_by_generic_constraints() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 106, 57);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");
    state.window_mut(id).expect("window").constraints = WindowConstraints {
        min_width: Some(400),
        min_height: Some(300),
        max_width: Some(1000),
        max_height: Some(900),
        ..WindowConstraints::default()
    };

    let filtered = state.filter_x11_geometry(
        snapshot.handle,
        X11Geometry {
            x: -20,
            y: 30,
            width: 1200,
            height: 100,
        },
    );
    assert_eq!(
        filtered,
        Some(X11Geometry {
            x: -20,
            y: 30,
            width: 1000,
            height: 300,
        })
    );
}

#[test]
fn x11_published_state_updates_generic_window_state() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 107, 58);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");

    assert!(state.apply_x11_published_state(
        snapshot.handle,
        X11PublishedState {
            fullscreen: true,
            maximized: false,
            hidden: false,
            activated: true,
        }
    ));
    assert_eq!(
        state.window(id).expect("window").state.mode(),
        ToplevelMode::Fullscreen
    );
}

#[test]
fn same_window_focus_refresh_does_not_requeue_backend_activation() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 301, 301));
    state.focused_window_id = Some(id);
    let _ = state.take_backend_commands();

    assert_eq!(state.update_desktop_focus_window(301, true), Some(id));
    assert!(state.take_backend_commands().is_empty());
}

#[test]
fn pointer_enter_focus_rejects_auxiliary_x11_windows() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut popup = x11_snapshot(generation, 302, 302);
    popup.window_types = X11WindowTypes::new(vec![X11WindowType::PopupMenu]);
    let popup_id = insert_x11(&mut state, popup);

    assert_eq!(
        state.focus_desktop_window(popup_id, WindowFocusReason::PointerEnter),
        WindowFocusOutcome::Unavailable
    );
}

#[test]
fn pointer_press_activation_is_a_noop_for_focused_topmost_window() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 303, 303));
    state.focused_window_id = Some(id);
    let _ = state.take_backend_commands();

    assert_eq!(
        state.activate_desktop_window(id, WindowFocusReason::PointerPress),
        WindowActivationOutcome::Unavailable
    );
    assert!(state.take_backend_commands().is_empty());
}

#[test]
fn pointer_press_activation_restores_minimized_window() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 304))
        .expect("insert window");
    state
        .window_mut(id)
        .expect("window")
        .state
        .mark_minimized_without_surfaces();

    let outcome = state.activate_desktop_window(id, WindowFocusReason::PointerPress);

    assert_eq!(outcome, WindowActivationOutcome::Unavailable);
    assert!(state.window(id).expect("window").state.is_minimized());
    assert_eq!(state.focused_window_id, None);
}

#[test]
fn exact_window_action_outcomes_distinguish_unavailable_and_no_change() {
    let mut state = CompositorState::new(None);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 306))
        .expect("insert window");

    assert_eq!(
        state.minimize_desktop_window_outcome(WindowId::new(NonZeroU64::new(999).unwrap())),
        WindowActionOutcome::Unavailable
    );
    assert_eq!(
        state.restore_minimized_desktop_window_outcome(id),
        WindowActionOutcome::NoChange
    );

    state
        .window_mut(id)
        .expect("window")
        .state
        .mark_minimized_without_surfaces();
    assert_eq!(
        state.minimize_desktop_window_outcome(id),
        WindowActionOutcome::NoChange
    );
}

#[test]
fn exact_x11_close_uses_the_existing_backend_close_command() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 307, 307));
    let _ = state.take_backend_commands();

    assert_eq!(
        state.close_desktop_window_outcome(id),
        WindowActionOutcome::Changed
    );
    assert_eq!(state.window_exit_payloads.len(), 0);
    assert!(matches!(
        state.take_backend_commands().as_slice(),
        [crate::compositor::window_backend::WindowBackendCommand::Close { window }] if *window == id
    ));
}

#[test]
fn raise_window_id_is_a_noop_when_the_window_family_is_already_topmost() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let id = insert_x11(&mut state, x11_snapshot(generation, 305, 305));
    let _ = state.take_backend_commands();

    assert!(!state.raise_window_id(id));
    assert!(state.take_backend_commands().is_empty());
}

#[test]
fn already_topmost_transient_family_does_not_queue_duplicate_restack() {
    let mut state = CompositorState::new(None);
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let parent = x11_snapshot(generation, 306, 306);
    let parent_id = insert_x11(&mut state, parent.clone());
    let mut dialog = x11_snapshot(generation, 307, 307);
    dialog.window_types = X11WindowTypes::new(vec![X11WindowType::Dialog]);
    dialog.transient_for = Some(parent.handle);
    let dialog_id = insert_x11(&mut state, dialog);
    let _ = state.take_backend_commands();

    assert_eq!(state.window_stacking, vec![parent_id, dialog_id]);
    assert!(state.raise_window_id(parent_id));
    assert!(state.take_backend_commands().is_empty());
}

#[test]
fn output_sized_normal_x11_window_still_receives_window_open_when_policy_is_off() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset_with_maximized_policy(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
        false,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 401, 401);
    let window_id = insert_x11(&mut state, snapshot.clone());
    let maximized_geometry =
        state.window_geometry_for_surface_mode(snapshot.surface_id, ToplevelMode::Maximized);
    state
        .window_mut(window_id)
        .expect("X11 window")
        .x11_geometry
        .as_mut()
        .expect("X11 frame geometry")
        .frame = maximized_geometry;
    let initial_placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        maximized_geometry.width,
        maximized_geometry.height,
        initial_placement,
    ));
    assert!(state.set_surface_placement(snapshot.surface_id, maximized_geometry.placement));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");

    assert_eq!(
        state.window(window_id).expect("X11 window").state.mode(),
        ToplevelMode::Normal
    );
    assert_eq!(
        state.current_root_window_geometry(snapshot.surface_id),
        Some(maximized_geometry)
    );
    assert!(state.maybe_begin_window_open_animation(snapshot.surface_id));
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    // Scale fades the window in while it grows.
    assert!(state.presentation_animator.has_opacity_track(scene_node_id));
}

#[test]
fn maximized_x11_window_skips_window_open_when_policy_is_off() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset_with_maximized_policy(
        &mut state,
        crate::animation_control::AnimationPreset::Fluid,
        false,
    );
    assert_eq!(
        state.animation_control.effective_effect(
            crate::animation_control::AnimationSlot::WindowOpen,
            crate::animation_control::AnimationRuntimeCapabilities::default(),
        ),
        crate::animation_control::AnimationEffect::WindowGlide
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let mut snapshot = x11_snapshot(generation, 402, 402);
    snapshot.state.maximized = true;
    let window_id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(window_id)
        .expect("window group node");
    let maximized_geometry =
        state.window_geometry_for_surface_mode(snapshot.surface_id, ToplevelMode::Maximized);
    assert!(state.apply_initial_x11_state(snapshot.handle, snapshot.state, snapshot.geometry));
    let canonical_opacity = state
        .window(window_id)
        .expect("X11 window")
        .canonical_opacity();
    let transaction_count = state.presentation_animator.transaction_count();

    assert_eq!(
        state.window(window_id).expect("X11 window").state.mode(),
        ToplevelMode::Maximized
    );
    // The client has not redrawn at the new size yet, so only the visual
    // geometry is maximized.
    assert_eq!(
        state.current_visual_root_window_geometry(snapshot.surface_id),
        Some(maximized_geometry)
    );
    assert!(!state.maybe_begin_window_open_animation(snapshot.surface_id));
    assert!(
        !state
            .presentation_animator
            .has_geometry_track(scene_node_id)
    );
    assert!(!state.presentation_animator.has_opacity_track(scene_node_id));
    assert_eq!(
        state.presentation_animator.transaction_count(),
        transaction_count
    );
    assert_eq!(
        state
            .window(window_id)
            .expect("X11 window")
            .canonical_opacity(),
        canonical_opacity
    );
}

#[test]
fn special_workspace_dim_anchors_above_every_regular_surface() {
    use super::scene_order::SPECIAL_WORKSPACE_DIM_ALPHA;
    use super::tiled_layout_tests::test_renderable_surface;
    use crate::compositor::SpecialWorkspaceDim;

    let mut state = CompositorState::new(None);
    let special = crate::wm::SpecialWorkspaceId::DEFAULT;
    let regular = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(regular, 451))
        .expect("window");
    state.window_mut(regular).expect("window").management = Some(WindowManagementState::new(
        WorkspaceLocation::Regular(state.active_workspace()),
    ));
    insert_window_in_special(&mut state, 452, special);
    let surfaces = [
        test_renderable_surface(451, 64, 64),
        test_renderable_surface(452, 64, 64),
    ];

    assert!(
        !state
            .special_workspace_dim(AnimationTime::from_nanos(0), &surfaces, &[451, 452])
            .is_active()
    );

    assert!(
        state
            .workspace_manager
            .set_visible_special_workspace(Some(special))
    );
    assert_eq!(
        state.special_workspace_dim(AnimationTime::from_nanos(0), &surfaces, &[451, 452]),
        SpecialWorkspaceDim::new(SPECIAL_WORKSPACE_DIM_ALPHA, Some(452)),
        "the dim sits between the regular window and the special window"
    );
    assert_eq!(
        state.special_workspace_dim(AnimationTime::from_nanos(0), &surfaces[..1], &[451]),
        SpecialWorkspaceDim::new(SPECIAL_WORKSPACE_DIM_ALPHA, None),
        "an empty special dims every regular surface"
    );
}

fn special_id(value: u32) -> crate::wm::SpecialWorkspaceId {
    crate::wm::SpecialWorkspaceId::new(value).expect("non-zero special workspace")
}

fn managed_location(state: &CompositorState, id: WindowId) -> Option<WorkspaceLocation> {
    state
        .window(id)
        .and_then(|window| window.management)
        .map(|management| management.location())
}

#[test]
fn new_toplevel_joins_the_visible_special_workspace() {
    let mut state = CompositorState::new(None);
    let special = special_id(1);
    assert_eq!(
        state.toggle_special_workspace(special),
        crate::wm::SpecialWorkspaceToggleOutcome::Opened { id: special }
    );

    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 451))
        .expect("window");

    assert_eq!(
        managed_location(&state, id),
        Some(WorkspaceLocation::Special(special))
    );
}

#[test]
fn new_toplevel_without_a_visible_special_joins_the_active_regular_workspace() {
    let mut state = CompositorState::new(None);
    let regular = state.active_workspace();
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(id, 452))
        .expect("window");

    assert_eq!(
        managed_location(&state, id),
        Some(WorkspaceLocation::Regular(regular))
    );
}

#[test]
fn dialog_child_follows_its_parent_location_not_the_visible_special() {
    let mut state = CompositorState::new(None);
    let regular = state.active_workspace();
    let parent_id = state.allocate_window_id().expect("parent id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(parent_id, 453))
        .expect("parent");
    assert_eq!(
        state.toggle_special_workspace(special_id(1)),
        crate::wm::SpecialWorkspaceToggleOutcome::Opened { id: special_id(1) }
    );

    let child_id = state.allocate_window_id().expect("child id");
    let mut child = DesktopWindow::new_xdg(child_id, 454);
    child.relationships.transient_for = Some(parent_id);
    state.insert_desktop_window(child).expect("child");

    assert_eq!(
        managed_location(&state, parent_id),
        Some(WorkspaceLocation::Regular(regular))
    );
    assert_eq!(
        managed_location(&state, child_id),
        Some(WorkspaceLocation::Regular(regular))
    );
}

#[test]
fn special_emptiness_tracks_managed_windows_in_that_special() {
    let mut state = CompositorState::new(None);
    let special = special_id(3);
    assert!(state.special_workspace_is_empty(special));

    let _window = insert_window_in_special(&mut state, 455, special);

    assert!(!state.special_workspace_is_empty(special));
    assert!(state.special_workspace_is_empty(special_id(4)));
}

#[test]
fn special_launch_claims_only_empty_specials_and_suppresses_repeats_until_timeout() {
    let mut state = CompositorState::new(None);
    let special = special_id(2);
    let now = std::time::Instant::now();

    assert!(state.claim_special_workspace_launch(special, now));
    assert!(!state.claim_special_workspace_launch(special, now));
    assert!(
        !state.claim_special_workspace_launch(special, now + std::time::Duration::from_secs(4))
    );
    assert!(state.claim_special_workspace_launch(special, now + std::time::Duration::from_secs(6)));

    insert_window_in_special(&mut state, 456, special_id(1));
    assert!(!state.claim_special_workspace_launch(special_id(1), now));
}

#[test]
fn special_launch_pending_clears_when_a_window_maps_into_that_special() {
    let mut state = CompositorState::new(None);
    let special = special_id(2);
    let now = std::time::Instant::now();
    assert!(state.claim_special_workspace_launch(special, now));

    state.toggle_special_workspace(special);
    let window = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_xdg(window, 457))
        .expect("window");
    assert_eq!(
        managed_location(&state, window),
        Some(WorkspaceLocation::Special(special))
    );

    // The launched window leaves again; the special is empty and unpending.
    state.window_mut(window).expect("window").management = None;
    assert!(state.claim_special_workspace_launch(special, now));
}

#[test]
fn releasing_a_special_launch_allows_an_immediate_retry() {
    let mut state = CompositorState::new(None);
    let special = special_id(2);
    let now = std::time::Instant::now();
    assert!(state.claim_special_workspace_launch(special, now));
    state.release_special_workspace_launch(special);
    assert!(state.claim_special_workspace_launch(special, now));
}

#[test]
fn rounded_window_corners_apply_only_in_normal_mode() {
    let mut state = CompositorState::new(None);
    state.window_corner_radius = 12.0;
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 214, 75);
    let id = state.allocate_window_id().expect("window id");
    state
        .insert_desktop_window(DesktopWindow::new_x11(id, snapshot.clone()))
        .expect("insert X11 window");
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    let surfaces = state.renderable_surfaces.clone();

    let masks = state.window_corner_masks(&surfaces);
    assert_eq!(masks.len(), 1);
    assert_eq!(masks[0].radius, 12.0);
    assert_eq!(masks[0].root_surface_id, snapshot.surface_id);
    assert_eq!(masks[0].insets, [0.0; 4]);
    assert!(
        state
            .window_corner_coverage(&surfaces[0], (10, 20))
            .is_some()
    );

    for mode in [ToplevelMode::Maximized, ToplevelMode::Fullscreen] {
        state.window_mut(id).expect("window").state.set_mode(mode);
        assert!(state.window_corner_masks(&surfaces).is_empty(), "{mode:?}");
        assert!(state.window_corner_coverage(&surfaces[0], (0, 0)).is_none());
    }
    state
        .window_mut(id)
        .expect("window")
        .state
        .set_mode(ToplevelMode::Normal);
    assert_eq!(state.window_corner_masks(&surfaces).len(), 1);

    state.window_corner_radius = 0.0;
    assert!(state.window_corner_masks(&surfaces).is_empty());
}

#[test]
fn x11_client_resize_requests_apply_immediately_while_policy_changes_animate() {
    let mut state = CompositorState::new(None);
    super::window_open_animation_tests::set_window_open_preset(
        &mut state,
        crate::animation_control::AnimationPreset::Astrea,
    );
    let generation = XwaylandGeneration::new(NonZeroU64::new(1).unwrap());
    let snapshot = x11_snapshot(generation, 117, 68);
    let id = insert_x11(&mut state, snapshot.clone());
    let placement = state.surface_placement(snapshot.surface_id);
    state.append_renderable_surface(x11_shm_surface(
        snapshot.surface_id,
        snapshot.geometry.width,
        snapshot.geometry.height,
        placement,
    ));
    state
        .surface_presentation_generations
        .insert(snapshot.surface_id, 1);
    state.rebuild_active_scene_view();
    state.presentation_animator.set_enabled(true);
    let scene_node_id = state
        .scene_node_id_for_window_group(id)
        .expect("window group node");

    let mut grown = snapshot.geometry;
    grown.width += 200;
    grown.height += 120;
    assert!(state.set_x11_geometry_from_source(
        snapshot.handle,
        grown,
        X11GeometryAuthoritySource::ClientConfigureRequest,
    ));
    assert!(
        !state
            .presentation_animator
            .has_geometry_track(scene_node_id),
        "a client resizing itself is shown at its new size at once"
    );

    let mut shrunk = grown;
    shrunk.width -= 100;
    assert!(state.set_x11_geometry(snapshot.handle, shrunk));
    assert!(
        state
            .presentation_animator
            .has_geometry_track(scene_node_id),
        "a size the compositor chooses still animates"
    );
}
