//! Which window may be scanned out on a hardware overlay plane.
//!
//! The overlay plane sits above the primary plane, so a promoted window's
//! client buffer replaces the primary composition only inside its own
//! rectangle. That is sound when the window is the topmost application, is
//! shown by exactly one buffer at 1:1 scale, lies inside the output, and no
//! visible content is stacked above it inside that rectangle. Content above it
//! elsewhere stays on the primary plane, which is why this is a rectangle test
//! and not the whole-output test the primary Direct Scanout path applies.

use super::{DecorationRenderInstance, RenderableSurface, SurfaceTargetRect, WindowVisualGroup};
use crate::render_backend::buffer::BufferSize;

/// Why a scene has no overlay-promotable window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverlayPromotionRejection {
    NoApplicationWindow,
    /// The window is made of more than one visible surface (subsurfaces).
    MultipleVisibleSurfaces,
    /// The window rectangle is empty or not fully inside the output.
    OutsideOutput,
    /// Visible content is stacked above the window inside its rectangle.
    ContentAbove,
    /// The compositor draws its frame (title bar, border) inside the client area.
    ServerSideDecoration,
    /// Rounded corners leave no interior for an overlay, which is square.
    RoundedCorners,
    NonDmabuf,
    FormatNotProvenOpaque,
    ColorRequiresComposition,
    /// The buffer is not shown 1:1 at its target rectangle (scale, viewport,
    /// transform, or a size that differs from the rectangle).
    BufferNotOneToOne,
    VisualClipPresent,
    ResizePreviewActive,
    AnimationTransform,
    PresentationOpacity,
    PresentationClip,
    /// An effect draws above the window or over the whole output.
    EffectAboveWindow,
    WorkspaceOverview,
    WorkspaceTransition,
    SpecialWorkspace,
    /// The special workspace dim is drawn over every regular window.
    SpecialWorkspaceDim,
    LifecycleAnimation,
    WindowExitAnimation,
    DragIcon,
    InputPopupVisible,
    FullscreenUnderlay,
    /// A window is being moved or resized, or its geometry is pending.
    WindowInteraction,
    OwnerMissing,
    PendingOrUnpublishedWork,
}

impl OverlayPromotionRejection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoApplicationWindow => "no_application_window",
            Self::MultipleVisibleSurfaces => "multiple_visible_surfaces",
            Self::OutsideOutput => "outside_output",
            Self::ContentAbove => "content_above",
            Self::ServerSideDecoration => "server_side_decoration",
            Self::RoundedCorners => "rounded_corners",
            Self::NonDmabuf => "non_dmabuf",
            Self::FormatNotProvenOpaque => "format_not_proven_opaque",
            Self::ColorRequiresComposition => "color_requires_composition",
            Self::BufferNotOneToOne => "buffer_not_one_to_one",
            Self::VisualClipPresent => "visual_clip_present",
            Self::ResizePreviewActive => "resize_preview_active",
            Self::AnimationTransform => "animation_transform",
            Self::PresentationOpacity => "presentation_opacity",
            Self::PresentationClip => "presentation_clip",
            Self::EffectAboveWindow => "effect_above_window",
            Self::WorkspaceOverview => "workspace_overview",
            Self::WorkspaceTransition => "workspace_transition",
            Self::SpecialWorkspace => "special_workspace",
            Self::SpecialWorkspaceDim => "special_workspace_dim",
            Self::LifecycleAnimation => "lifecycle_animation",
            Self::WindowExitAnimation => "window_exit_animation",
            Self::DragIcon => "drag_icon",
            Self::InputPopupVisible => "input_popup_visible",
            Self::FullscreenUnderlay => "fullscreen_underlay",
            Self::WindowInteraction => "window_interaction",
            Self::OwnerMissing => "owner_missing",
            Self::PendingOrUnpublishedWork => "pending_or_unpublished_work",
        }
    }
}

/// A window whose client buffer may be scanned out on an overlay plane.
#[derive(Debug, Clone)]
pub struct OverlayPromotionCandidate {
    pub surface_id: u32,
    pub root_surface_id: u32,
    pub surface_scene_node_id: crate::core::SceneNodeId,
    pub window_scene_node_id: crate::core::SceneNodeId,
    /// Where the whole buffer lands on the output, in output pixels.
    pub target: SurfaceTargetRect,
    /// The part of `target` an overlay plane scans out. The whole buffer for a
    /// square window; for a rounded one, the interior inside the corner arcs,
    /// so the primary plane keeps drawing the rounded ring around it.
    pub promoted: SurfaceTargetRect,
    /// Exact full-window offload, or None for the existing aligned 1:1 path.
    pub offload_geometry: Option<crate::native::kms::AtomicPlaneGeometry>,
    /// The buffer is ARGB8888 but the client declared the promoted part
    /// opaque, so it may be scanned out as XRGB8888 (same bytes, alpha
    /// ignored).
    pub opaque_alias: bool,
    pub render_generation: u64,
    pub content_epoch: u64,
    pub generation: u64,
    pub surface_presentation_generation: u64,
    pub commit_sequence: super::SurfaceCommitSequence,
    pub buffer_identity: crate::render_backend::buffer::BufferIdentity,
    pub buffer: crate::render_backend::buffer::DmabufBufferHandle,
    pub buffer_size: BufferSize,
    pub output_size: BufferSize,
}

/// The geometric choice: which surface of which window, and where it lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverlayPromotionSelection {
    pub root_surface_id: u32,
    pub surface_id: u32,
    pub surface_index: usize,
    pub target: SurfaceTargetRect,
}

fn primitive_rect(
    primitive: &crate::compositor::DecorationRenderPrimitive,
) -> (i32, i32, u32, u32) {
    use crate::compositor::DecorationRenderPrimitive as Primitive;
    let rect = match primitive {
        Primitive::SolidRect { rect, .. }
        | Primitive::Image { rect, .. }
        | Primitive::Text { rect, .. } => rect,
    };
    (rect.x, rect.y, rect.width, rect.height)
}

/// Whether any decoration primitive, placed at `origin`, intersects `target`.
fn decoration_primitive_rects_overlap(
    rects: impl IntoIterator<Item = (i32, i32, u32, u32)>,
    origin: (i32, i32),
    target: SurfaceTargetRect,
) -> bool {
    rects.into_iter().any(|(x, y, width, height)| {
        width > 0
            && height > 0
            && SurfaceTargetRect::new(
                origin.0.saturating_add(x),
                origin.1.saturating_add(y),
                width,
                height,
            )
            .intersects(target)
    })
}

/// The interior of a window with rounded corners that an overlay may cover.
///
/// `insets` are the buffer extents outside the window geometry (left, top,
/// right, bottom), so the rounded window is `target` shrunk by them. The
/// interior is that rectangle shrunk by the corner radius (plus a pixel of
/// anti-aliasing and one of rounding slack) on every side, which keeps the
/// overlay clear of the arcs. `None` when nothing is left.
pub(crate) fn rounded_window_interior(
    target: SurfaceTargetRect,
    insets: [f32; 4],
    radius: f32,
) -> Option<SurfaceTargetRect> {
    let to_px = |value: f32| -> i64 {
        if value.is_finite() && value > 0.0 {
            value.ceil() as i64
        } else {
            0
        }
    };
    let margin = to_px(radius) + 2;
    let left = i64::from(target.x()) + to_px(insets[0]) + margin;
    let top = i64::from(target.y()) + to_px(insets[1]) + margin;
    let right = i64::from(target.x()) + i64::from(target.width()) - to_px(insets[2]) - margin;
    let bottom = i64::from(target.y()) + i64::from(target.height()) - to_px(insets[3]) - margin;
    if right <= left || bottom <= top {
        return None;
    }
    Some(SurfaceTargetRect::new(
        i32::try_from(left).ok()?,
        i32::try_from(top).ok()?,
        u32::try_from(right - left).ok()?,
        u32::try_from(bottom - top).ok()?,
    ))
}

/// Whether `region`, in surface-local pixels, covers all of `rect` (given in
/// output pixels for a surface whose top-left is at `origin`).
pub(crate) fn opaque_region_covers(
    region: &super::SurfaceOpaqueRegion,
    rect: SurfaceTargetRect,
    origin: (i32, i32),
) -> bool {
    use crate::effects::{EffectRect, EffectRegion};
    match region {
        super::SurfaceOpaqueRegion::None => false,
        super::SurfaceOpaqueRegion::Full => true,
        super::SurfaceOpaqueRegion::Partial(_) => {
            let Some(local) = EffectRect::new(
                rect.x().saturating_sub(origin.0),
                rect.y().saturating_sub(origin.1),
                rect.width(),
                rect.height(),
            ) else {
                return false;
            };
            let opaque = super::blur_assignment::opaque_effect_region(region, (0, 0));
            EffectRegion::from_rect(local).subtract(&opaque).is_empty()
        }
    }
}

/// Pick the topmost application window and check the rectangle rules.
#[allow(clippy::too_many_arguments)]
pub(crate) fn select_overlay_promotion_surface(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    render_targets: &[SurfaceTargetRect],
    popup_surface_ids: &[u32],
    output_size: BufferSize,
    is_application_group: impl Fn(u32) -> bool,
) -> Result<OverlayPromotionSelection, OverlayPromotionRejection> {
    let output_rect = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
    let groups =
        WindowVisualGroup::stack_order_with_popups(surfaces, decorations, popup_surface_ids);
    let visible = |index: &usize| {
        render_targets
            .get(*index)
            .is_some_and(|target| target.intersects(output_rect))
    };
    let (group_index, _) = groups.iter().enumerate().rev().find(|(_, group)| {
        is_application_group(group.root_surface_id())
            && !popup_surface_ids.contains(&group.root_surface_id())
            && group.surface_indices().iter().any(visible)
    }).ok_or(OverlayPromotionRejection::NoApplicationWindow)?;
    check_overlay_group(surfaces, decorations, render_targets, output_rect, &groups, group_index)
}

/// Evaluate each visible application independently. Even an unpromotable
/// higher group still occludes lower groups: no assumption about DRM zpos.
pub(crate) fn select_overlay_promotion_surfaces(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    render_targets: &[SurfaceTargetRect],
    popup_surface_ids: &[u32],
    output_size: BufferSize,
    is_application_group: impl Fn(u32) -> bool,
    limit: usize,
) -> Vec<Result<OverlayPromotionSelection, OverlayPromotionRejection>> {
    let output_rect = SurfaceTargetRect::new(0, 0, output_size.width, output_size.height);
    let groups = WindowVisualGroup::stack_order_with_popups(surfaces, decorations, popup_surface_ids);
    groups.iter().enumerate().rev().filter(|(_, group)| {
        is_application_group(group.root_surface_id())
            && !popup_surface_ids.contains(&group.root_surface_id())
            && group.surface_indices().iter().any(|index| render_targets.get(*index).is_some_and(|target| target.intersects(output_rect)))
    }).take(limit).map(|(index, _)| check_overlay_group(
        surfaces, decorations, render_targets, output_rect, &groups, index,
    )).collect()
}

fn check_overlay_group(
    surfaces: &[RenderableSurface],
    decorations: &[DecorationRenderInstance],
    render_targets: &[SurfaceTargetRect],
    output_rect: SurfaceTargetRect,
    groups: &[WindowVisualGroup],
    group_index: usize,
) -> Result<OverlayPromotionSelection, OverlayPromotionRejection> {
    let group = &groups[group_index];
    let visible = |index: &usize| render_targets.get(*index).is_some_and(|target| target.intersects(output_rect));
    let mut visible_indices = group.surface_indices().iter().copied().filter(visible);
    let surface_index = visible_indices
        .next()
        .ok_or(OverlayPromotionRejection::NoApplicationWindow)?;
    if visible_indices.next().is_some() {
        return Err(OverlayPromotionRejection::MultipleVisibleSurfaces);
    }
    let surface = surfaces
        .get(surface_index)
        .ok_or(OverlayPromotionRejection::NoApplicationWindow)?;
    let target = *render_targets
        .get(surface_index)
        .ok_or(OverlayPromotionRejection::NoApplicationWindow)?;
    if target.width() == 0
        || target.height() == 0
        || target.intersection(output_rect) != Some(target)
    {
        return Err(OverlayPromotionRejection::OutsideOutput);
    }
    // The compositor's own frame (title bar, border) stays on the primary
    // plane, so it only blocks promotion when it draws inside the client area.
    if group
        .decoration_index()
        .and_then(|index| decorations.get(index))
        .is_some_and(|decoration| {
            let (origin_x, origin_y) = decoration.origin();
            decoration_primitive_rects_overlap(
                decoration
                    .primitives()
                    .iter()
                    .map(|primitive| primitive_rect(primitive)),
                (origin_x, origin_y),
                target,
            )
        })
    {
        return Err(OverlayPromotionRejection::ServerSideDecoration);
    }

    for above in groups.iter().skip(group_index + 1) {
        if above.surface_indices().iter().any(|index| {
            render_targets
                .get(*index)
                .is_some_and(|other| other.intersects(target))
        }) {
            return Err(OverlayPromotionRejection::ContentAbove);
        }
        if let Some(decoration) = above
            .decoration_index()
            .and_then(|index| decorations.get(index))
            && !decoration.primitives().is_empty()
        {
            let (x, y, width, height) = decoration.scene_snapshot().bounds();
            if width > 0
                && height > 0
                && SurfaceTargetRect::new(x, y, width, height).intersects(target)
            {
                return Err(OverlayPromotionRejection::ContentAbove);
            }
        }
    }

    Ok(OverlayPromotionSelection {
        root_surface_id: group.root_surface_id(),
        surface_id: surface.surface_id,
        surface_index,
        target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::render;
    use crate::compositor::{
        RenderableSurfaceDamage, SurfaceCommitSequence, SurfacePlacement, SurfaceRenderBackend,
    };
    use crate::render_backend::buffer::{
        BufferIdAllocator, BufferIdentity, CommittedSurfaceBuffer,
    };
    use std::sync::{Mutex, OnceLock};
    use wayland_server::protocol::wl_output;

    fn test_surface(surface_id: u32, x: i32, y: i32, width: u32, height: u32) -> RenderableSurface {
        static IDS: OnceLock<Mutex<BufferIdAllocator>> = OnceLock::new();
        let identity: BufferIdentity = IDS
            .get_or_init(|| Mutex::new(BufferIdAllocator::default()))
            .lock()
            .expect("test buffer identity allocator")
            .allocate()
            .expect("test buffer identity");
        RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id,
            x: 0,
            y: 0,
            width,
            height,
            placement: SurfacePlacement::absolute_root_at(x, y),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: CommittedSurfaceBuffer::shm_snapshot(
                identity,
                BufferSize::new(width, height).expect("test surface size"),
                vec![0; (width * height) as usize],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: RenderableSurfaceDamage::full(),
        }
    }

    fn select(
        surfaces: &[RenderableSurface],
        apps: &[u32],
    ) -> Result<OverlayPromotionSelection, OverlayPromotionRejection> {
        let origins = render::surface_origins(surfaces);
        let render_targets = render::surface_render_space_targets(surfaces, &origins, 1.0);
        select_overlay_promotion_surface(
            surfaces,
            &[],
            &render_targets,
            &[],
            BufferSize::new(1280, 800).expect("test output size"),
            |root| apps.contains(&root),
        )
    }

    #[test]
    fn multiple_candidates_are_disjoint_and_occluded_groups_stay_composited() {
        let surfaces = vec![
            test_surface(10, 0, 0, 500, 400),
            test_surface(20, 600, 0, 500, 400),
            test_surface(30, 0, 0, 200, 200),
        ];
        let origins = render::surface_origins(&surfaces);
        let targets = render::surface_render_space_targets(&surfaces, &origins, 1.0);
        let selected = select_overlay_promotion_surfaces(&surfaces, &[], &targets, &[],
            BufferSize::new(1280, 800).unwrap(), |_| true, 8);
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].as_ref().unwrap().surface_id, 30);
        assert_eq!(selected[1].as_ref().unwrap().surface_id, 20);
        assert_eq!(selected[2], Err(OverlayPromotionRejection::ContentAbove));
    }

    #[test]
    fn picks_the_topmost_application_and_its_target() {
        let surfaces = vec![
            test_surface(10, 0, 0, 1280, 800),
            test_surface(20, 100, 60, 640, 480),
        ];
        let selection = select(&surfaces, &[10, 20]).unwrap();
        assert_eq!(selection.root_surface_id, 20);
        assert_eq!(selection.surface_id, 20);
        assert_eq!(selection.target, SurfaceTargetRect::new(100, 60, 640, 480));
    }

    #[test]
    fn a_title_bar_above_the_client_area_does_not_overlap_it() {
        let target = SurfaceTargetRect::new(100, 80, 640, 480);
        // Title bar occupies y 50..80 at the frame origin (100, 50).
        let bar = [(0, 0, 640, 30)];
        assert!(!decoration_primitive_rects_overlap(bar, (100, 50), target));
        // A border rect that reaches into the client area does.
        let border = [(0, 0, 640, 40)];
        assert!(decoration_primitive_rects_overlap(border, (100, 50), target));
        // Empty primitives never overlap.
        assert!(!decoration_primitive_rects_overlap([(0, 0, 0, 10)], (100, 80), target));
    }

    #[test]
    fn rounded_interior_stays_clear_of_the_corner_arcs() {
        let target = SurfaceTargetRect::new(0, 40, 1200, 760);
        // 12 px radius: 12 + 2 slack on every side.
        assert_eq!(
            rounded_window_interior(target, [0.0; 4], 12.0),
            Some(SurfaceTargetRect::new(14, 54, 1172, 732))
        );
        // CSD shadow margins are outside the rounded window.
        assert_eq!(
            rounded_window_interior(target, [10.0, 10.0, 10.0, 10.0], 12.0),
            Some(SurfaceTargetRect::new(24, 64, 1152, 712))
        );
        // A window smaller than its own corner margins has no interior.
        assert_eq!(
            rounded_window_interior(SurfaceTargetRect::new(0, 0, 20, 20), [0.0; 4], 12.0),
            None
        );
    }

    #[test]
    fn a_client_opaque_region_must_cover_the_promoted_rectangle() {
        use crate::compositor::{SurfaceOpaqueRect, SurfaceOpaqueRegion};
        let promoted = SurfaceTargetRect::new(114, 74, 600, 400);
        let origin = (100, 60);
        assert!(!opaque_region_covers(&SurfaceOpaqueRegion::None, promoted, origin));
        assert!(opaque_region_covers(&SurfaceOpaqueRegion::Full, promoted, origin));
        // Local rect is (14, 14, 600, 400).
        let covering = SurfaceOpaqueRegion::Partial(vec![SurfaceOpaqueRect::new(0, 0, 640, 480).unwrap()]);
        assert!(opaque_region_covers(&covering, promoted, origin));
        let short = SurfaceOpaqueRegion::Partial(vec![SurfaceOpaqueRect::new(0, 0, 640, 300).unwrap()]);
        assert!(!opaque_region_covers(&short, promoted, origin));
    }

    #[test]
    fn no_application_window_is_rejected() {
        let surfaces = vec![test_surface(5, 0, 0, 1280, 40)];
        assert_eq!(
            select(&surfaces, &[]),
            Err(OverlayPromotionRejection::NoApplicationWindow)
        );
    }

    #[test]
    fn a_layer_above_that_overlaps_the_window_blocks_promotion() {
        let surfaces = vec![
            test_surface(10, 0, 40, 1280, 760),
            test_surface(5, 0, 0, 1280, 60),
        ];
        assert_eq!(
            select(&surfaces, &[10]),
            Err(OverlayPromotionRejection::ContentAbove)
        );
    }

    #[test]
    fn a_layer_above_that_stays_clear_of_the_window_is_fine() {
        // Top bar above and dock on the right edge: the window sits between.
        let surfaces = vec![
            test_surface(10, 0, 40, 1200, 760),
            test_surface(5, 0, 0, 1280, 40),
            test_surface(6, 1200, 40, 80, 760),
        ];
        let selection = select(&surfaces, &[10]).unwrap();
        assert_eq!(selection.surface_id, 10);
        assert_eq!(selection.target, SurfaceTargetRect::new(0, 40, 1200, 760));
    }

    #[test]
    fn a_window_that_leaves_the_output_is_rejected() {
        let surfaces = vec![test_surface(10, 200, 0, 1280, 800)];
        assert_eq!(
            select(&surfaces, &[10]),
            Err(OverlayPromotionRejection::OutsideOutput)
        );
    }

    #[test]
    fn a_window_with_visible_subsurfaces_is_rejected() {
        let root = test_surface(10, 0, 0, 1280, 800);
        let mut child = test_surface(11, 0, 0, 320, 240);
        child.placement = SurfacePlacement::subsurface(10, 0, 0);
        assert_eq!(
            select(&[root, child], &[10]),
            Err(OverlayPromotionRejection::MultipleVisibleSurfaces)
        );
    }

    #[test]
    fn a_window_beneath_another_application_is_not_promoted_over_it() {
        // The topmost application is chosen; an obstructing window above the
        // lower one never makes the lower one the answer.
        let surfaces = vec![
            test_surface(10, 0, 0, 1000, 700),
            test_surface(20, 200, 100, 400, 300),
        ];
        assert_eq!(select(&surfaces, &[10, 20]).unwrap().root_surface_id, 20);
    }
}
