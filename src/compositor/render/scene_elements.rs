use super::*;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SceneSurfaceSnapshot {
    pub(super) surface_id: u32,
    pub(super) generation: u64,
    pub(super) target: SurfaceTargetRect,
    pub(super) visible_target: SurfaceTargetRect,
    pub(super) backing_target: Option<SurfaceTargetRect>,
    pub(super) content_regions: Vec<SurfaceRenderPlan>,
    pub(super) buffer_width: u32,
    pub(super) buffer_height: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderSceneElement {
    pub(super) id: RenderSceneElementId,
    pub(super) kind: RenderSceneElementKind,
    pub(super) target: SurfaceTargetRect,
    pub(super) visible_target: SurfaceTargetRect,
    pub(super) backing_target: Option<SurfaceTargetRect>,
    pub(super) content_regions: Vec<SurfaceRenderPlan>,
    pub(super) content_uv: SurfaceUvQuad,
    pub(super) generation: u64,
    pub(super) buffer_size: BufferSize,
    buffer_source: SurfaceBufferSource,
    edge_fill_targets: Option<(SurfaceTargetRect, SurfaceTargetRect)>,
    pub(super) damage: RenderableSurfaceDamage,
}

impl RenderSceneElement {
    pub fn from_surface(surface: &RenderableSurface, target: SurfaceTargetRect) -> Self {
        Self::from_surface_with_aperture(surface, target, surface.visual_clip.clone())
    }

    pub fn from_surface_with_clip(
        surface: &RenderableSurface,
        target: SurfaceTargetRect,
        visual_clip: Option<SurfaceTargetRect>,
    ) -> Self {
        Self::from_surface_with_aperture(
            surface,
            target,
            visual_clip.map(SurfaceVisualAperture::logical_only),
        )
    }

    pub fn from_surface_with_aperture(
        surface: &RenderableSurface,
        target: SurfaceTargetRect,
        visual_aperture: Option<SurfaceVisualAperture>,
    ) -> Self {
        let content_regions =
            surface_render_plans_with_aperture(surface, target, visual_aperture.as_ref());
        let visible_target = content_regions
            .iter()
            .map(|plan| plan.content_target)
            .reduce(SurfaceTargetRect::union)
            .unwrap_or(target);
        Self {
            id: RenderSceneElementId::Surface(surface.surface_id),
            kind: RenderSceneElementKind::ClientSurface,
            target,
            visible_target,
            backing_target: xwayland_visual_backing_target(surface, visual_aperture.as_ref()),
            content_uv: content_regions
                .iter()
                .find(|plan| !plan.edge_fill)
                .map_or(SurfaceUvQuad::FULL, |plan| plan.content_uv),
            content_regions,
            generation: surface.generation,
            buffer_size: surface.buffer_size(),
            buffer_source: surface.buffer_source(),
            edge_fill_targets: visual_aperture
                .as_ref()
                .and_then(SurfaceVisualAperture::edge_fill_targets),
            damage: surface.damage.clone(),
        }
    }

    pub const fn id(&self) -> RenderSceneElementId {
        self.id
    }

    pub const fn kind(&self) -> RenderSceneElementKind {
        self.kind
    }

    pub const fn target(&self) -> SurfaceTargetRect {
        self.target
    }

    pub const fn visible_target(&self) -> SurfaceTargetRect {
        self.visible_target
    }

    pub const fn backing_target(&self) -> Option<SurfaceTargetRect> {
        self.backing_target
    }

    pub fn content_regions(&self) -> &[SurfaceRenderPlan] {
        &self.content_regions
    }

    #[allow(dead_code)]
    pub(crate) const fn content_uv(&self) -> SurfaceUvQuad {
        self.content_uv
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub const fn buffer_size(&self) -> BufferSize {
        self.buffer_size
    }

    pub const fn buffer_source(&self) -> SurfaceBufferSource {
        self.buffer_source
    }

    /// See [`SurfaceVisualAperture::edge_fill_targets`].
    pub const fn edge_fill_targets(&self) -> Option<(SurfaceTargetRect, SurfaceTargetRect)> {
        self.edge_fill_targets
    }

    pub const fn damage(&self) -> &RenderableSurfaceDamage {
        &self.damage
    }

    pub fn output_damage_targets_for_buffer_rect(
        &self,
        rect: SurfaceDamageRect,
    ) -> Vec<SurfaceTargetRect> {
        let visible_content_targets = || {
            self.content_regions
                .iter()
                .map(|plan| plan.content_target)
                .filter(|target| target.width() > 0 && target.height() > 0)
                .collect::<Vec<_>>()
        };
        if self.target.width() == 0 || self.target.height() == 0 {
            return Vec::new();
        }
        let Some(mapping) = self.content_regions.iter().find_map(|plan| plan.mapping) else {
            return visible_content_targets();
        };
        let mapped = match mapping.map_buffer_rect_to_surface(rect) {
            None => return visible_content_targets(),
            Some(None) => return Vec::new(),
            Some(Some(mapped)) => mapped,
        };
        let extent = mapping.surface_extent();
        let right_edge = mapped.x.saturating_add(mapped.width);
        let bottom_edge = mapped.y.saturating_add(mapped.height);
        let Some(left) = scale_rect_edge(mapped.x, extent.width, self.target.width(), false) else {
            return visible_content_targets();
        };
        let Some(top) = scale_rect_edge(mapped.y, extent.height, self.target.height(), false)
        else {
            return visible_content_targets();
        };
        let Some(right) = scale_rect_edge(right_edge, extent.width, self.target.width(), true)
        else {
            return visible_content_targets();
        };
        let Some(bottom) = scale_rect_edge(bottom_edge, extent.height, self.target.height(), true)
        else {
            return visible_content_targets();
        };
        if right <= left || bottom <= top {
            return Vec::new();
        }
        let projected = SurfaceTargetRect::new(
            i32_saturating_add_u32(self.target.x(), left),
            i32_saturating_add_u32(self.target.y(), top),
            right - left,
            bottom - top,
        );
        self.content_regions
            .iter()
            .filter_map(|plan| {
                if plan.edge_fill {
                    // Any of its pixels may come from the damaged ones.
                    Some(plan.content_target)
                } else {
                    projected.intersection(plan.content_target)
                }
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderSceneElementId {
    Surface(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderSceneElementKind {
    ClientSurface,
}

pub(super) fn scene_surface_snapshots(
    surfaces: &[RenderableSurface],
    output_scale: f64,
) -> Vec<SceneSurfaceSnapshot> {
    let elements = render_scene_elements_for_surfaces(surfaces, output_scale);
    scene_surface_snapshots_from_elements(&elements)
}

pub fn render_scene_elements_for_surfaces(
    surfaces: &[RenderableSurface],
    output_scale: f64,
) -> Vec<RenderSceneElement> {
    let assignments = surface_render_space_assignments(surfaces, output_scale);
    surfaces
        .iter()
        .zip(assignments)
        .map(|(surface, assignment)| {
            RenderSceneElement::from_surface_with_aperture(
                surface,
                assignment.target,
                assignment.visual_clip,
            )
        })
        .collect()
}

pub(super) fn scene_surface_snapshots_from_elements(
    elements: &[RenderSceneElement],
) -> Vec<SceneSurfaceSnapshot> {
    elements
        .iter()
        .map(|element| {
            let RenderSceneElementId::Surface(surface_id) = element.id;
            SceneSurfaceSnapshot {
                surface_id,
                generation: element.generation,
                target: element.target,
                visible_target: element.visible_target,
                backing_target: element.backing_target,
                content_regions: element.content_regions.clone(),
                buffer_width: element.buffer_size.width,
                buffer_height: element.buffer_size.height,
            }
        })
        .collect()
}
