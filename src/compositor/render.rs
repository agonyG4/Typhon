mod cpu_raster;
use cpu_raster::*;
mod coordinates;
use coordinates::*;
pub use coordinates::{
    cursor_damage_rect, normalized_output_scale, output_scale_key, scale_desktop_visual_state,
    scale_logical_coordinate, scale_logical_extent,
};
mod placement;
// Preserve the existing internal render module paths for callers and tests.
#[allow(unused_imports)]
pub use placement::surface_local_point_at_origin;
use placement::*;
pub use placement::{
    server_frame_rects_by_surface, server_frame_rects_for_surface,
    surface_local_point_for_assignment, surface_logical_extent, surface_origin, surface_origins,
};
mod geometry;
#[allow(unused_imports)]
pub use geometry::clip_surface_render_plan;
use geometry::*;
pub use geometry::{
    ServerFrameColor, ServerFrameRect, SurfaceRenderPlan, SurfaceTargetRect, SurfaceVisualAperture,
    surface_render_plan, surface_render_plan_with_clip, surface_render_plans_with_aperture,
    xwayland_visual_backing_target,
};
mod damage;
use damage::*;
mod render_space;
use render_space::*;
pub use render_space::{
    FrozenLifecycleRenderLayout, SurfaceRenderSpaceAssignment, surface_render_space_assignments,
    surface_render_space_targets,
};
mod cpu_composition;
pub use cpu_composition::compose_output;
use cpu_composition::*;
mod decoration_raster;
use decoration_raster::*;
mod scene_elements;
use scene_elements::*;
pub use scene_elements::{
    RenderSceneElement, RenderSceneElementId, RenderSceneElementKind,
    render_scene_elements_for_surfaces,
};
mod visual_stack;
use visual_stack::*;
pub use visual_stack::{
    VisualGroupId, VisualStackGroup, WindowVisualGroup, shared_visual_stack_groups,
    visual_stack_groups, window_visual_stack_order,
};
mod decoration_projection;
use decoration_projection::*;
pub use decoration_projection::{DecorationRenderInstance, DecorationSceneSnapshot};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::sync::Arc;

use super::WindowId;
use super::decoration::render_plan::{DecorationRenderPlan, DecorationRenderPrimitive};
use super::decoration::types::DecorationRect;
use super::{
    ClientCursorRenderState, RenderableSurface, RenderableSurfaceDamage, RootPlacementMode,
    SurfaceBufferMapping, SurfaceDamageRect, SurfaceGeometryRect, SurfaceRenderBackend,
    SurfaceUvQuad,
};
use crate::core::SceneNodeId;
use crate::cursor_theme::{CompositorCursorImage, shared_compositor_cursor_image};
use crate::presentation_animation::{
    PresentationClipRect, PresentationGroupClip, PresentationGroupOpacity,
    PresentationGroupTransform, PresentationRect,
};
use crate::render_backend::buffer::{BufferSize, SurfaceBufferSource};
#[cfg(test)]
use wayland_server::protocol::wl_output;

pub const OUTPUT_BACKGROUND: u32 = 0xff08_0a0e;
#[cfg(test)]
pub const CURSOR_FILL: u32 = 0xffff_ffff;
#[cfg(test)]
pub const CURSOR_OUTLINE: u32 = 0xff10_1116;
pub const FIRST_SURFACE_OFFSET: (i32, i32) = (72, 72);
pub const SURFACE_CASCADE_STEP: i32 = 32;
pub const SERVER_FRAME_BORDER_THICKNESS: i32 = 6;
pub const SERVER_FRAME_BORDER_COLOR: u32 = 0xff0a_0d12;
pub const SERVER_FRAME_TITLEBAR_COLOR: u32 = 0xff1a_2029;
pub const SERVER_FRAME_SEPARATOR_COLOR: u32 = 0xff2e_3644;
pub const OUTPUT_SCALE_DENOMINATOR: u32 = 120;
pub const MAX_BUFFER_AGE: u32 = 4;

pub const fn cascaded_root_position(root_index: usize) -> (i32, i32) {
    let cascade = root_index as i32 * SURFACE_CASCADE_STEP;
    (
        FIRST_SURFACE_OFFSET.0 + cascade,
        FIRST_SURFACE_OFFSET.1 + cascade,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopVisualState {
    pub cursor: Option<(i32, i32)>,
}

impl DesktopVisualState {
    pub const fn wallpaper_only() -> Self {
        Self { cursor: None }
    }

    pub const fn with_cursor(cursor_x: i32, cursor_y: i32) -> Self {
        Self {
            cursor: Some((cursor_x, cursor_y)),
        }
    }
}

impl Default for DesktopVisualState {
    fn default() -> Self {
        Self::with_cursor(640, 400)
    }
}

pub struct DesktopComposeRequest<'a> {
    pub frame: &'a mut [u32],
    pub frame_width: u32,
    pub frame_height: u32,
    pub output_scale: f64,
    pub surfaces: &'a [RenderableSurface],
    pub external_overlay_surface_ids: Vec<u32>,
    pub special_workspace_dim: SpecialWorkspaceDim,
    pub content_generation: u64,
    pub visual_state: DesktopVisualState,
    pub client_cursor: Option<ClientCursorRenderState<'a>>,
}

/// Full-output black dim behind a visible special workspace. Drawn as one
/// premultiplied quad immediately before the visual group that contains
/// `anchor_surface_id`; `None` anchors it after every group.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpecialWorkspaceDim {
    alpha: f32,
    anchor_surface_id: Option<u32>,
}

impl SpecialWorkspaceDim {
    pub fn new(alpha: f32, anchor_surface_id: Option<u32>) -> Self {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return Self::default();
        }
        Self {
            alpha,
            anchor_surface_id,
        }
    }

    pub fn is_active(self) -> bool {
        self.alpha > 0.0
    }

    pub fn alpha(self) -> f32 {
        self.alpha
    }

    pub fn anchor_surface_id(self) -> Option<u32> {
        self.anchor_surface_id
    }

    /// Premultiplied black at the dim opacity: scaling destination channels
    /// by `1 - alpha` is exactly this over-composite.
    pub fn premultiplied_rgba(self) -> [u8; 4] {
        [0, 0, 0, (self.alpha * 255.0).round() as u8]
    }

    /// Mixes the dim into a scene signature. Inactive dims leave the
    /// signature untouched so unchanged scenes keep their identity.
    pub fn fold_signature(self, signature: u64) -> u64 {
        if !self.is_active() {
            return signature;
        }
        let mut signature = signature ^ u64::from(self.alpha.to_bits());
        signature = signature.wrapping_mul(0x1000_0000_01b3);
        signature ^ u64::from(self.anchor_surface_id.unwrap_or(u32::MAX))
    }

    /// Index of the visual group the dim precedes. `groups.len()` means the
    /// dim follows every group. `None` when the dim is inactive.
    pub fn group_index(
        self,
        groups: &[WindowVisualGroup],
        surfaces: &[RenderableSurface],
    ) -> Option<usize> {
        if !self.is_active() {
            return None;
        }
        let Some(anchor) = self.anchor_surface_id else {
            return Some(groups.len());
        };
        Some(
            groups
                .iter()
                .position(|group| {
                    group.surface_indices().iter().any(|&surface_index| {
                        surfaces
                            .get(surface_index)
                            .is_some_and(|surface| surface.surface_id == anchor)
                    })
                })
                .unwrap_or(groups.len()),
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DesktopSceneRebuildKind {
    #[default]
    None,
    Full,
    Partial,
}

impl DesktopSceneRebuildKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Full => "full",
            Self::Partial => "partial",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BufferAge {
    #[default]
    Reset,
    Age(u32),
    Unknown,
}

impl BufferAge {
    pub const fn normalized(self) -> Self {
        match self {
            Self::Age(0) => Self::Reset,
            Self::Age(age) if age > MAX_BUFFER_AGE => Self::Age(MAX_BUFFER_AGE),
            age => age,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DesktopFrameCopyKind {
    #[default]
    None,
    Full,
    Partial,
}

impl DesktopFrameCopyKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Full => "full",
            Self::Partial => "partial",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DamageDebugStats {
    pub kind: DesktopSceneRebuildKind,
    pub rect_count: u32,
    pub damaged_area: u32,
    pub frame_area: u32,
}

impl DamageDebugStats {
    pub fn full(frame_width: u32, frame_height: u32) -> Self {
        let frame_area = frame_width.saturating_mul(frame_height);
        Self {
            kind: DesktopSceneRebuildKind::Full,
            rect_count: (frame_area > 0) as u32,
            damaged_area: frame_area,
            frame_area,
        }
    }

    pub fn partial<const N: usize>(
        frame_width: u32,
        frame_height: u32,
        rects: [Option<SurfaceDamageRect>; N],
    ) -> Self {
        let mut rect_count = 0;
        let mut damaged_area = 0u32;
        for rect in rects.into_iter().flatten() {
            rect_count += 1;
            damaged_area = damaged_area.saturating_add(rect.width.saturating_mul(rect.height));
        }
        Self {
            kind: if rect_count == 0 {
                DesktopSceneRebuildKind::None
            } else {
                DesktopSceneRebuildKind::Partial
            },
            rect_count,
            damaged_area,
            frame_area: frame_width.saturating_mul(frame_height),
        }
    }

    pub fn coverage_percent(self) -> u32 {
        if self.frame_area == 0 {
            return 0;
        }
        self.damaged_area.saturating_mul(100) / self.frame_area
    }

    fn from_output_rects(frame_width: u32, frame_height: u32, rects: &[OutputRect]) -> Self {
        let mut rect_count = 0;
        let mut damaged_area = 0u32;
        for rect in rects {
            if rect.width == 0 || rect.height == 0 {
                continue;
            }
            rect_count += 1;
            damaged_area = damaged_area.saturating_add(rect.width.saturating_mul(rect.height));
        }
        Self {
            kind: if rect_count == 0 {
                DesktopSceneRebuildKind::None
            } else {
                DesktopSceneRebuildKind::Partial
            },
            rect_count,
            damaged_area,
            frame_area: frame_width.saturating_mul(frame_height),
        }
    }
}

struct SceneFullRebuild<'a> {
    frame_width: u32,
    frame_height: u32,
    surfaces: &'a [RenderableSurface],
    content_generation: u64,
    output_scale_key: u32,
    output_scale: f64,
    snapshots: Vec<SceneSurfaceSnapshot>,
}

#[derive(Debug)]
pub struct DesktopSceneRenderer {
    cursor_image: Arc<CompositorCursorImage>,
    scene: Vec<u32>,
    scene_width: u32,
    scene_height: u32,
    scene_output_scale_key: u32,
    scene_content_generation: u64,
    scene_generation: u64,
    scene_surface_snapshots: Vec<SceneSurfaceSnapshot>,
    scene_popup_surface_ids: Vec<u32>,
    last_rebuild_damage_rects: Vec<OutputRect>,
    last_rebuild_kind: DesktopSceneRebuildKind,
    last_frame_copy_kind: DesktopFrameCopyKind,
    last_damage_debug_stats: DamageDebugStats,
    last_orphan_decoration_count: u32,
    reusable_frame_key: Option<ReusableFrameKey>,
    reusable_frame_had_client_cursor: bool,
    decoration_instances: Vec<DecorationRenderInstance>,
    decoration_damage_rects: Vec<DecorationRect>,
    popup_surface_ids: Vec<u32>,
    presentation_opacities: HashMap<u32, f32>,
    presentation_clips: HashMap<u32, PresentationClipRect>,
    presentation_owner_roots: HashMap<u32, u32>,
    special_workspace_dim: SpecialWorkspaceDim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReusableFrameKey {
    width: u32,
    height: u32,
    output_scale_key: u32,
    visual_state: DesktopVisualState,
}

impl DesktopSceneRenderer {
    pub fn with_cursor_image(cursor_image: Arc<CompositorCursorImage>) -> Self {
        Self {
            cursor_image,
            scene: Vec::new(),
            scene_width: 0,
            scene_height: 0,
            scene_output_scale_key: 0,
            scene_content_generation: 0,
            scene_generation: 0,
            scene_surface_snapshots: Vec::new(),
            scene_popup_surface_ids: Vec::new(),
            last_rebuild_damage_rects: Vec::new(),
            last_rebuild_kind: DesktopSceneRebuildKind::default(),
            last_frame_copy_kind: DesktopFrameCopyKind::default(),
            last_damage_debug_stats: DamageDebugStats::default(),
            last_orphan_decoration_count: 0,
            reusable_frame_key: None,
            reusable_frame_had_client_cursor: false,
            decoration_instances: Vec::new(),
            decoration_damage_rects: Vec::new(),
            popup_surface_ids: Vec::new(),
            presentation_opacities: HashMap::new(),
            presentation_clips: HashMap::new(),
            presentation_owner_roots: HashMap::new(),
            special_workspace_dim: SpecialWorkspaceDim::default(),
        }
    }

    pub fn set_presentation_projection(
        &mut self,
        opacities: &[PresentationGroupOpacity],
        owner_roots: impl IntoIterator<Item = (u32, u32)>,
    ) {
        self.set_presentation_projection_with_clips(opacities, &[], owner_roots);
    }

    pub fn set_presentation_projection_with_clips(
        &mut self,
        opacities: &[PresentationGroupOpacity],
        clips: &[PresentationGroupClip],
        owner_roots: impl IntoIterator<Item = (u32, u32)>,
    ) {
        let next_opacities = opacities
            .iter()
            .map(|entry| (entry.root_surface_id, entry.opacity.get() as f32))
            .collect::<HashMap<_, _>>();
        let next_clips = clips
            .iter()
            .filter_map(|entry| {
                entry
                    .presented_clip
                    .map(|rect| (entry.root_surface_id, rect))
            })
            .collect::<HashMap<_, _>>();
        let next_owner_roots = owner_roots.into_iter().collect::<HashMap<_, _>>();
        if next_opacities == self.presentation_opacities
            && next_clips == self.presentation_clips
            && next_owner_roots == self.presentation_owner_roots
        {
            return;
        }
        self.presentation_opacities = next_opacities;
        self.presentation_clips = next_clips;
        self.presentation_owner_roots = next_owner_roots;
        self.scene_width = 0;
        self.scene_height = 0;
        self.scene_surface_snapshots.clear();
        self.reusable_frame_key = None;
    }

    /// A dim change alters pixels outside any surface snapshot, so it forces a
    /// full scene rebuild the same way a presentation projection change does.
    pub fn set_special_workspace_dim(&mut self, dim: SpecialWorkspaceDim) {
        if dim == self.special_workspace_dim {
            return;
        }
        self.special_workspace_dim = dim;
        self.scene_width = 0;
        self.scene_height = 0;
        self.scene_surface_snapshots.clear();
        self.reusable_frame_key = None;
    }

    pub fn set_cursor_image(&mut self, cursor_image: Arc<CompositorCursorImage>) {
        self.cursor_image = cursor_image;
        self.reusable_frame_key = None;
    }

    pub fn set_decoration_instances(&mut self, instances: &[DecorationRenderInstance]) {
        if self.decoration_instances == instances {
            return;
        }
        let previous = self
            .decoration_instances
            .iter()
            .map(DecorationRenderInstance::scene_snapshot)
            .collect::<Vec<_>>();
        let current = instances
            .iter()
            .map(DecorationRenderInstance::scene_snapshot)
            .collect::<Vec<_>>();
        self.decoration_damage_rects = previous
            .into_iter()
            .chain(current)
            .map(|snapshot| {
                let (x, y, width, height) = snapshot.bounds();
                DecorationRect::new(x, y, width, height)
            })
            .collect();
        self.decoration_instances.clear();
        self.decoration_instances.extend_from_slice(instances);
    }

    pub fn set_popup_surface_ids(&mut self, popup_surface_ids: &[u32]) {
        let mut normalized = popup_surface_ids.to_vec();
        normalized.sort_unstable();
        normalized.dedup();
        if self.popup_surface_ids == normalized {
            return;
        }
        self.popup_surface_ids = normalized;
        self.reusable_frame_key = None;
    }

    pub fn compose(
        &mut self,
        frame: &mut [u32],
        frame_width: u32,
        frame_height: u32,
        surfaces: &[RenderableSurface],
        visual_state: DesktopVisualState,
    ) {
        self.rebuild_scene(
            frame_width,
            frame_height,
            surfaces,
            self.scene_content_generation + 1,
            1.0,
            BufferAge::Age(1),
        );
        self.copy_scene_to_frame(frame, frame_width, frame_height);
        self.decoration_damage_rects.clear();
        if let Some((cursor_x, cursor_y)) = visual_state.cursor {
            draw_cursor(
                frame,
                frame_width,
                frame_height,
                cursor_x,
                cursor_y,
                &self.cursor_image,
            );
        }
    }

    pub fn compose_with_generation(
        &mut self,
        frame: &mut [u32],
        frame_width: u32,
        frame_height: u32,
        surfaces: &[RenderableSurface],
        content_generation: u64,
        visual_state: DesktopVisualState,
    ) {
        self.rebuild_scene(
            frame_width,
            frame_height,
            surfaces,
            content_generation,
            1.0,
            BufferAge::Age(1),
        );
        self.copy_scene_to_frame(frame, frame_width, frame_height);
        self.decoration_damage_rects.clear();
        if let Some((cursor_x, cursor_y)) = visual_state.cursor {
            draw_cursor(
                frame,
                frame_width,
                frame_height,
                cursor_x,
                cursor_y,
                &self.cursor_image,
            );
        }
    }

    pub fn compose_request(&mut self, request: DesktopComposeRequest<'_>) {
        self.compose_request_internal(request, false, BufferAge::Age(1));
    }

    pub fn compose_reusing_frame(&mut self, request: DesktopComposeRequest<'_>) {
        self.compose_request_internal(request, true, BufferAge::Age(1));
    }

    pub fn compose_request_with_buffer_age(
        &mut self,
        request: DesktopComposeRequest<'_>,
        buffer_age: BufferAge,
    ) {
        self.compose_request_internal(request, true, buffer_age);
    }

    fn compose_request_internal(
        &mut self,
        request: DesktopComposeRequest<'_>,
        reuse_frame: bool,
        buffer_age: BufferAge,
    ) {
        let DesktopComposeRequest {
            frame,
            frame_width,
            frame_height,
            output_scale,
            surfaces,
            external_overlay_surface_ids,
            special_workspace_dim,
            content_generation,
            visual_state,
            client_cursor,
        } = request;
        self.set_special_workspace_dim(special_workspace_dim);
        let (base_surfaces, overlay_surfaces) =
            split_external_overlay_surfaces(surfaces, &external_overlay_surface_ids);
        let scene_surfaces = if external_overlay_surface_ids.is_empty() {
            surfaces
        } else {
            base_surfaces.as_slice()
        };

        self.rebuild_scene(
            frame_width,
            frame_height,
            scene_surfaces,
            content_generation,
            output_scale,
            if external_overlay_surface_ids.is_empty() {
                buffer_age
            } else {
                BufferAge::Reset
            },
        );
        let output_scale_key = output_scale_key(output_scale);
        let scaled_visual_state = scale_desktop_visual_state(visual_state, output_scale);
        let frame_key = ReusableFrameKey {
            width: frame_width,
            height: frame_height,
            output_scale_key,
            visual_state: scaled_visual_state,
        };
        let has_partial_damage =
            !self.last_rebuild_damage_rects.is_empty() || !self.decoration_damage_rects.is_empty();
        let partial_frame_copy = reuse_frame
            && self.reusable_frame_key == Some(frame_key)
            && scaled_visual_state.cursor.is_none()
            && client_cursor.is_none()
            && !self.reusable_frame_had_client_cursor
            && self.last_rebuild_kind != DesktopSceneRebuildKind::Full
            && has_partial_damage
            && frame.len() == self.scene.len();
        let no_frame_copy = reuse_frame
            && self.reusable_frame_key == Some(frame_key)
            && scaled_visual_state.cursor.is_none()
            && client_cursor.is_none()
            && !self.reusable_frame_had_client_cursor
            && self.last_rebuild_kind == DesktopSceneRebuildKind::None
            && frame.len() == self.scene.len();
        if partial_frame_copy {
            self.copy_scene_damage_to_frame(frame, frame_width, frame_height, output_scale);
        } else if no_frame_copy {
            self.last_frame_copy_kind = DesktopFrameCopyKind::None;
        } else {
            self.copy_scene_to_frame(frame, frame_width, frame_height);
        }
        if !overlay_surfaces.is_empty() {
            draw_client_surfaces_scaled(
                frame,
                frame_width,
                frame_height,
                &overlay_surfaces,
                output_scale,
            );
        }
        if client_cursor.is_none()
            && let Some((cursor_x, cursor_y)) = scaled_visual_state.cursor
        {
            draw_cursor(
                frame,
                frame_width,
                frame_height,
                cursor_x,
                cursor_y,
                &self.cursor_image,
            );
        }
        if let Some(cursor) = client_cursor {
            draw_client_cursor(frame, frame_width, frame_height, cursor, output_scale);
        }
        self.decoration_damage_rects.clear();
        self.reusable_frame_key = reuse_frame.then_some(frame_key);
        self.reusable_frame_had_client_cursor = reuse_frame && client_cursor.is_some();
    }

    pub fn scene_generation(&self) -> u64 {
        self.scene_generation
    }

    pub fn last_rebuild_kind(&self) -> DesktopSceneRebuildKind {
        self.last_rebuild_kind
    }

    pub fn last_frame_copy_kind(&self) -> DesktopFrameCopyKind {
        self.last_frame_copy_kind
    }

    pub fn last_damage_debug_stats(&self) -> DamageDebugStats {
        self.last_damage_debug_stats
    }

    pub fn last_orphan_decoration_count(&self) -> u32 {
        self.last_orphan_decoration_count
    }

    fn rebuild_scene(
        &mut self,
        frame_width: u32,
        frame_height: u32,
        surfaces: &[RenderableSurface],
        content_generation: u64,
        output_scale: f64,
        buffer_age: BufferAge,
    ) {
        self.last_orphan_decoration_count =
            WindowVisualGroup::orphan_decoration_count(surfaces, &self.decoration_instances);
        let output_scale_key = output_scale_key(output_scale);

        let pixel_count = frame_width.saturating_mul(frame_height) as usize;
        let scene_ready = self.scene_width == frame_width
            && self.scene_height == frame_height
            && self.scene_output_scale_key == output_scale_key
            && self.scene.len() == pixel_count
            && self.scene_popup_surface_ids == self.popup_surface_ids;
        let decoration_dirty = !self.decoration_damage_rects.is_empty();
        if scene_ready && self.scene_content_generation == content_generation && !decoration_dirty {
            self.last_rebuild_damage_rects.clear();
            self.last_rebuild_kind = DesktopSceneRebuildKind::None;
            self.last_damage_debug_stats = DamageDebugStats::partial(frame_width, frame_height, []);
            return;
        }

        let elements = render_scene_elements_for_surfaces(surfaces, output_scale);
        let snapshots = scene_surface_snapshots_from_elements(&elements);
        if scene_ready
            && self.rebuild_scene_from_age(
                frame_width,
                frame_height,
                surfaces,
                content_generation,
                output_scale,
                &elements,
                &snapshots,
                buffer_age,
            )
        {
            return;
        }

        self.rebuild_full_scene(SceneFullRebuild {
            frame_width,
            frame_height,
            surfaces,
            content_generation,
            output_scale_key,
            output_scale,
            snapshots,
        });
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot scene rebuild path passes borrowed frame state directly to avoid transient config allocation"
    )]
    fn rebuild_scene_from_old_snapshots(
        &mut self,
        frame_width: u32,
        frame_height: u32,
        surfaces: &[RenderableSurface],
        content_generation: u64,
        output_scale: f64,
        elements: &[RenderSceneElement],
        snapshots: &[SceneSurfaceSnapshot],
    ) -> bool {
        let Some(mut damage_rects) = partial_scene_damage_rects(
            &self.scene_surface_snapshots,
            elements,
            snapshots,
            frame_width,
            frame_height,
        ) else {
            return false;
        };
        damage_rects.extend(self.decoration_damage_rects.iter().filter_map(|rect| {
            decoration_damage_output_rect(*rect, output_scale, frame_width, frame_height)
        }));
        damage_rects = coalesce_output_rects(damage_rects);

        if damage_rects.is_empty() {
            self.scene_content_generation = content_generation;
            self.scene_surface_snapshots = snapshots.to_vec();
            self.last_rebuild_damage_rects.clear();
            self.last_rebuild_kind = DesktopSceneRebuildKind::None;
            self.last_damage_debug_stats = DamageDebugStats::partial(frame_width, frame_height, []);
            return true;
        }

        for damage_rect in damage_rects.iter().copied() {
            fill_output_background_rect(&mut self.scene, frame_width, frame_height, damage_rect);
            draw_window_visual_groups(WindowVisualDrawRequest {
                frame: &mut self.scene,
                frame_width,
                frame_height,
                surfaces,
                snapshots,
                output_scale,
                decorations: &self.decoration_instances,
                popup_surface_ids: &self.popup_surface_ids,
                presentation_opacities: &self.presentation_opacities,
                presentation_clips: &self.presentation_clips,
                presentation_owner_roots: &self.presentation_owner_roots,
                special_workspace_dim: self.special_workspace_dim,
                clip: Some(damage_rect),
            });
        }

        self.scene_content_generation = content_generation;
        self.scene_surface_snapshots = snapshots.to_vec();
        self.scene_popup_surface_ids = self.popup_surface_ids.clone();
        self.last_rebuild_damage_rects = damage_rects;
        self.scene_generation = self.scene_generation.saturating_add(1);
        self.last_rebuild_kind = DesktopSceneRebuildKind::Partial;
        self.last_damage_debug_stats = DamageDebugStats::from_output_rects(
            frame_width,
            frame_height,
            &self.last_rebuild_damage_rects,
        );
        true
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot scene rebuild path passes borrowed frame state directly to avoid transient config allocation"
    )]
    fn rebuild_scene_from_age(
        &mut self,
        frame_width: u32,
        frame_height: u32,
        surfaces: &[RenderableSurface],
        content_generation: u64,
        output_scale: f64,
        elements: &[RenderSceneElement],
        snapshots: &[SceneSurfaceSnapshot],
        buffer_age: BufferAge,
    ) -> bool {
        match buffer_age.normalized() {
            BufferAge::Reset | BufferAge::Unknown => false,
            BufferAge::Age(_) => self.rebuild_scene_from_old_snapshots(
                frame_width,
                frame_height,
                surfaces,
                content_generation,
                output_scale,
                elements,
                snapshots,
            ),
        }
    }

    fn rebuild_full_scene(&mut self, rebuild: SceneFullRebuild<'_>) {
        let SceneFullRebuild {
            frame_width,
            frame_height,
            surfaces,
            content_generation,
            output_scale_key,
            output_scale,
            snapshots,
        } = rebuild;
        let pixel_count = frame_width.saturating_mul(frame_height) as usize;
        self.scene_width = frame_width;
        self.scene_height = frame_height;
        self.scene_output_scale_key = output_scale_key;
        self.scene_content_generation = content_generation;
        self.scene.resize(pixel_count, OUTPUT_BACKGROUND);
        self.scene.fill(OUTPUT_BACKGROUND);

        draw_window_visual_groups(WindowVisualDrawRequest {
            frame: &mut self.scene,
            frame_width,
            frame_height,
            surfaces,
            snapshots: &snapshots,
            output_scale,
            decorations: &self.decoration_instances,
            popup_surface_ids: &self.popup_surface_ids,
            presentation_opacities: &self.presentation_opacities,
            presentation_clips: &self.presentation_clips,
            presentation_owner_roots: &self.presentation_owner_roots,
            special_workspace_dim: self.special_workspace_dim,
            clip: None,
        });
        self.scene_surface_snapshots = snapshots;
        self.scene_popup_surface_ids = self.popup_surface_ids.clone();
        self.last_rebuild_damage_rects.clear();
        self.scene_generation = self.scene_generation.saturating_add(1);
        self.last_rebuild_kind = DesktopSceneRebuildKind::Full;
        self.last_damage_debug_stats = DamageDebugStats::full(frame_width, frame_height);
    }

    fn copy_scene_to_frame(&mut self, frame: &mut [u32], frame_width: u32, frame_height: u32) {
        if frame.len() == self.scene.len() {
            frame.copy_from_slice(&self.scene);
        } else {
            let _ = (frame_width, frame_height);
            frame.fill(OUTPUT_BACKGROUND);
        }
        self.last_frame_copy_kind = DesktopFrameCopyKind::Full;
    }

    fn copy_scene_damage_to_frame(
        &mut self,
        frame: &mut [u32],
        frame_width: u32,
        frame_height: u32,
        _output_scale: f64,
    ) {
        if frame.len() != self.scene.len() {
            self.copy_scene_to_frame(frame, frame_width, frame_height);
            return;
        }
        for rect in &self.last_rebuild_damage_rects {
            copy_scene_rect_to_frame(&self.scene, frame, frame_width, *rect);
        }
        self.last_frame_copy_kind = DesktopFrameCopyKind::Partial;
    }
}

fn split_external_overlay_surfaces(
    surfaces: &[RenderableSurface],
    external_overlay_surface_ids: &[u32],
) -> (Vec<RenderableSurface>, Vec<RenderableSurface>) {
    if external_overlay_surface_ids.is_empty() {
        return (Vec::new(), Vec::new());
    }
    surfaces
        .iter()
        .cloned()
        .partition(|surface| !external_overlay_surface_ids.contains(&surface.surface_id))
}

fn copy_scene_rect_to_frame(scene: &[u32], frame: &mut [u32], frame_width: u32, rect: OutputRect) {
    let frame_width = frame_width as usize;
    let left = rect.x.max(0) as usize;
    let top = rect.y.max(0) as usize;
    let width = rect.width as usize;
    let height = rect.height as usize;
    for y in top..top.saturating_add(height) {
        let start = y.saturating_mul(frame_width).saturating_add(left);
        let end = start.saturating_add(width);
        let Some(source_row) = scene.get(start..end) else {
            continue;
        };
        let Some(target_row) = frame.get_mut(start..end) else {
            continue;
        };
        target_row.copy_from_slice(source_row);
    }
}

fn decoration_damage_output_rect(
    rect: DecorationRect,
    output_scale: f64,
    frame_width: u32,
    frame_height: u32,
) -> Option<OutputRect> {
    OutputRect {
        x: scale_logical_coordinate(rect.x, output_scale),
        y: scale_logical_coordinate(rect.y, output_scale),
        width: scale_logical_extent(rect.width, output_scale),
        height: scale_logical_extent(rect.height, output_scale),
    }
    .clipped_to_output(frame_width, frame_height)
}

impl Default for DesktopSceneRenderer {
    fn default() -> Self {
        Self::with_cursor_image(shared_compositor_cursor_image())
    }
}

#[cfg(test)]
mod tests;
