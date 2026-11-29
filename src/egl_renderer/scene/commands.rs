use oblivion_one::compositor::{
    self, DecorationRenderInstance, DecorationRenderPrimitive, RenderableSurface,
    SurfaceOpaqueRect, SurfaceOpaqueRegion, VisualGroupId, clipped_decoration_text_geometry,
};

use super::super::{
    OutputFramebufferOrigin,
    geometry::{
        EglDrawCommand, EglDrawLayer, EglRect, EglTexturedVertex, EglUvRect, SurfaceSampling,
        push_draw_command, push_draw_command_with_uv, surface_sampling_for_plan,
    },
};

pub(in crate::egl_renderer) fn push_output_background_command(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    width: u32,
    height: u32,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    push_draw_command(
        vertices,
        commands,
        EglDrawLayer::Solid(compositor::ServerFrameColor::OutputBackground),
        EglRect::new(0.0, 0.0, width as f32, height as f32),
        width,
        height,
        framebuffer_origin,
    );
}

/// Full-output premultiplied black quad for the special workspace dim. It
/// carries no visual group, so it never takes part in client presentation
/// opacity or clip lookups.
pub(in crate::egl_renderer) fn push_special_workspace_dim_command(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    width: u32,
    height: u32,
    dim: compositor::SpecialWorkspaceDim,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    push_draw_command(
        vertices,
        commands,
        EglDrawLayer::SolidRgba(rgba_to_pixel(dim.premultiplied_rgba())),
        EglRect::new(0.0, 0.0, width as f32, height as f32),
        width,
        height,
        framebuffer_origin,
    );
}

pub(in crate::egl_renderer) fn push_egl_decoration_instance(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    output_width: u32,
    output_height: u32,
    instance: &DecorationRenderInstance,
    output_scale: f64,
    framebuffer_origin: OutputFramebufferOrigin,
    visual_group: Option<VisualGroupId>,
) {
    let command_start = commands.len();
    for primitive in instance.primitives() {
        match primitive {
            DecorationRenderPrimitive::SolidRect { rect, color } => {
                push_egl_decoration_rect(
                    vertices,
                    commands,
                    output_width,
                    output_height,
                    EglDrawLayer::SolidRgba(rgba_to_pixel(*color)),
                    instance,
                    *rect,
                    output_scale,
                    framebuffer_origin,
                );
            }
            DecorationRenderPrimitive::Image { rect, asset } => {
                push_egl_decoration_rect(
                    vertices,
                    commands,
                    output_width,
                    output_height,
                    EglDrawLayer::DecorationAsset(asset.asset_id()),
                    instance,
                    *rect,
                    output_scale,
                    framebuffer_origin,
                );
            }
            DecorationRenderPrimitive::Text {
                rect, clip, asset, ..
            } => push_egl_decoration_text(
                vertices,
                commands,
                output_width,
                output_height,
                instance,
                *rect,
                *clip,
                asset,
                output_scale,
                framebuffer_origin,
            ),
        }
    }
    for command in &mut commands[command_start..] {
        command.visual_group = visual_group;
    }
}

#[allow(clippy::too_many_arguments)]
fn push_egl_decoration_rect(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    output_width: u32,
    output_height: u32,
    layer: EglDrawLayer,
    instance: &DecorationRenderInstance,
    rect: oblivion_one::compositor::DecorationRect,
    output_scale: f64,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    let scale = output_scale.max(1.0) as f32;
    let (origin_x, origin_y) = instance.origin();
    let x = (origin_x.saturating_add(rect.x) as f32) * scale;
    let y = (origin_y.saturating_add(rect.y) as f32) * scale;
    push_draw_command(
        vertices,
        commands,
        layer,
        EglRect::new(x, y, rect.width as f32 * scale, rect.height as f32 * scale),
        output_width,
        output_height,
        framebuffer_origin,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_egl_decoration_text(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    output_width: u32,
    output_height: u32,
    instance: &DecorationRenderInstance,
    rect: oblivion_one::compositor::DecorationRect,
    clip: oblivion_one::compositor::DecorationRect,
    asset: &oblivion_one::compositor::DecorationRasterAsset,
    output_scale: f64,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    let scale = output_scale.max(1.0) as f32;
    let (origin_x, origin_y) = instance.origin();
    let Some(crop) = clipped_decoration_text_geometry(rect, clip) else {
        return;
    };
    let crop_rect = crop.rect;
    let uv = EglUvRect::new(crop.uv[0], crop.uv[1], crop.uv[2], crop.uv[3]);
    push_draw_command_with_uv(
        vertices,
        commands,
        EglDrawLayer::DecorationAsset(asset.asset_id()),
        EglRect::new(
            (origin_x.saturating_add(crop_rect.x) as f32) * scale,
            (origin_y.saturating_add(crop_rect.y) as f32) * scale,
            crop_rect.width as f32 * scale,
            crop_rect.height as f32 * scale,
        ),
        uv,
        SurfaceSampling::ScaledLinear,
        output_width,
        output_height,
        framebuffer_origin,
    );
}

pub(in crate::egl_renderer) fn rgba_to_pixel(color: [u8; 4]) -> u32 {
    (u32::from(color[3]) << 24)
        | (u32::from(color[0]) << 16)
        | (u32::from(color[1]) << 8)
        | u32::from(color[2])
}

// Raw surface geometry is independent of group opacity, rounded masks,
// decoration ordering and texture identity. Cache only a single un-clipped
// quad with ordinary buffer mapping; complex surfaces take the original path.
const MIN_CACHED_SURFACES: usize = 8;
const MAX_CACHED_SURFACES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceQuadKey {
    target: compositor::SurfaceTargetRect,
    output: (u32, u32, OutputFramebufferOrigin),
    buffer_size: (u32, u32),
    logical_size: (u32, u32),
    buffer_scale: u32,
    buffer_transform: wayland_server::protocol::wl_output::Transform,
    viewport_source: Option<[u64; 4]>,
    viewport_destination: Option<(u32, u32)>,
}

impl SurfaceQuadKey {
    fn new(
        surface: &RenderableSurface,
        assignment: &compositor::SurfaceRenderSpaceAssignment,
        width: u32,
        height: u32,
        origin: OutputFramebufferOrigin,
    ) -> Option<Self> {
        if assignment.visual_clip.is_some()
            || surface.content_uv_extent.is_some()
            || width == 0
            || height == 0
            || assignment.target.width() == 0
            || assignment.target.height() == 0
        {
            return None;
        }
        let size = surface.buffer_size();
        Some(Self {
            target: assignment.target,
            output: (width, height, origin),
            buffer_size: (size.width, size.height),
            logical_size: (surface.width, surface.height),
            buffer_scale: surface.buffer_scale,
            buffer_transform: surface.buffer_transform,
            viewport_source: surface.viewport_source.map(|v| {
                [
                    v.x.to_bits(),
                    v.y.to_bits(),
                    v.width.to_bits(),
                    v.height.to_bits(),
                ]
            }),
            viewport_destination: surface.viewport_destination.map(|v| (v.width, v.height)),
        })
    }
}

#[derive(Debug)]
struct SurfaceQuadEntry {
    key: SurfaceQuadKey,
    vertices: [EglTexturedVertex; 6],
    // No owned opacity Vec allocation in the cache.
    bounds: EglRect,
    sampling: SurfaceSampling,
    epoch: u64,
}

#[derive(Debug, Default)]
pub(in crate::egl_renderer) struct SurfaceQuadCache {
    entries: rustc_hash::FxHashMap<u32, SurfaceQuadEntry>,
    epoch: u64,
    enabled: bool,
    hits: usize,
    eligible: usize,
    cold_rebuilds: u8,
    cooldown: u8,
    next_cooldown: u8,
    suspended: bool,
    misses: usize,
    bypasses: usize,
    suspended_surfaces: usize,
}

impl SurfaceQuadCache {
    pub(in crate::egl_renderer) fn begin(&mut self, count: usize, enabled: bool) {
        self.hits = 0;
        self.eligible = 0;
        self.misses = 0;
        self.bypasses = 0;
        self.suspended_surfaces = 0;
        self.suspended = false;
        self.enabled = enabled && (MIN_CACHED_SURFACES..=MAX_CACHED_SURFACES).contains(&count);
        self.epoch = self.epoch.wrapping_add(1);
        if !self.enabled || self.epoch == 0 {
            self.entries.clear();
            self.cold_rebuilds = 0;
            self.cooldown = 0;
            self.next_cooldown = 4;
        } else if self.cooldown > 0 {
            self.cooldown -= 1;
            self.enabled = false;
            self.suspended = true;
        }
    }
    pub(in crate::egl_renderer) fn finish(&mut self) {
        if !self.enabled {
            return;
        }
        let epoch = self.epoch;
        self.entries.retain(|_, entry| entry.epoch == epoch);
        // With almost no reuse, hashing/copying/retaining entries costs more
        // than generating fresh quads. Probe again after a bounded cooldown.
        if self.eligible < 4 || self.hits * 4 < self.eligible {
            self.cold_rebuilds = self.cold_rebuilds.saturating_add(1);
            if self.cold_rebuilds >= 3 {
                self.entries.clear();
                self.cold_rebuilds = 0;
                self.cooldown = self.next_cooldown.max(4);
                self.next_cooldown = self.cooldown.saturating_mul(2).min(16);
            }
        } else {
            self.cold_rebuilds = 0;
            self.next_cooldown = 4;
        }
    }

    pub(in crate::egl_renderer) fn counters(&self) -> (usize, usize, usize, usize) {
        (
            self.hits,
            self.misses,
            self.bypasses,
            self.suspended_surfaces,
        )
    }

    /// Returns true when vertex generation and render-plan mapping were skipped.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::egl_renderer) fn push(
        &mut self,
        vertices: &mut Vec<EglTexturedVertex>,
        commands: &mut Vec<EglDrawCommand>,
        width: u32,
        height: u32,
        surface: &RenderableSurface,
        assignment: compositor::SurfaceRenderSpaceAssignment,
        origin: OutputFramebufferOrigin,
        visual_group: Option<VisualGroupId>,
    ) -> bool {
        let key = if self.enabled {
            SurfaceQuadKey::new(surface, &assignment, width, height, origin)
        } else {
            None
        };
        if let Some(key) = key {
            self.eligible += 1;
            if let Some(entry) = self
                .entries
                .get_mut(&surface.surface_id)
                .filter(|entry| entry.key == key)
            {
                entry.epoch = self.epoch;
                self.hits += 1;
                let vertex_start = vertices.len() as u32;
                vertices.extend_from_slice(&entry.vertices);
                commands.push(EglDrawCommand {
                    surface_alpha: surface.alpha_factor(),
                    layer: EglDrawLayer::Surface(surface.surface_id),
                    visual_group,
                    bounds: entry.bounds,
                    opaque_regions: opaque_regions_for_targets(surface, key.target, key.target),
                    presentation_clip: None,
                    corner_mask: None,
                    shadow_mask: None,
                    vertex_start,
                    vertex_count: 6,
                    sampling: entry.sampling,
                });
                return true;
            }
        }
        if key.is_some() {
            self.misses += 1;
        } else if self.suspended {
            self.suspended_surfaces += 1;
        } else {
            self.bypasses += 1;
        }
        let vstart = vertices.len();
        let cstart = commands.len();
        push_egl_surface_commands(
            vertices,
            commands,
            width,
            height,
            surface,
            assignment,
            origin,
            visual_group,
        );
        if let Some(key) = key
            && commands.len() == cstart + 1
            && vertices.len() == vstart + 6
            && (self.entries.len() < MAX_CACHED_SURFACES
                || self.entries.contains_key(&surface.surface_id))
        {
            let command = &commands[cstart];
            if command.layer == EglDrawLayer::Surface(surface.surface_id)
                && command.vertex_start as usize == vstart
                && command.vertex_count == 6
                && command.bounds == egl_rect_from_target(key.target)
            {
                let quad = vertices[vstart..]
                    .try_into()
                    .expect("six generated vertices");
                self.entries.insert(
                    surface.surface_id,
                    SurfaceQuadEntry {
                        key,
                        vertices: quad,
                        bounds: command.bounds,
                        sampling: command.sampling,
                        epoch: self.epoch,
                    },
                );
            }
        }
        false
    }
}

pub(in crate::egl_renderer) fn surface_quad_cache_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_INCREMENTAL_DRAW_COMMANDS").as_deref()
            != Some(std::ffi::OsStr::new("0"))
    })
}

#[allow(clippy::too_many_arguments)]
pub(in crate::egl_renderer) fn push_egl_surface_commands(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    width: u32,
    height: u32,
    surface: &RenderableSurface,
    render_assignment: compositor::SurfaceRenderSpaceAssignment,
    framebuffer_origin: OutputFramebufferOrigin,
    visual_group: Option<VisualGroupId>,
) {
    let command_start = commands.len();
    if let Some(bounds) =
        compositor::xwayland_visual_backing_target(surface, render_assignment.visual_clip.as_ref())
    {
        push_draw_command(
            vertices,
            commands,
            EglDrawLayer::Solid(compositor::ServerFrameColor::XwaylandBacking),
            EglRect::new(
                bounds.x() as f32,
                bounds.y() as f32,
                bounds.width() as f32,
                bounds.height() as f32,
            ),
            width,
            height,
            framebuffer_origin,
        );
    }
    for render_plan in compositor::surface_render_plans_with_aperture(
        surface,
        render_assignment.target,
        render_assignment.visual_clip.as_ref(),
    ) {
        push_egl_render_plan(
            vertices,
            commands,
            width,
            height,
            surface,
            render_plan,
            framebuffer_origin,
        );
    }
    for command in &mut commands[command_start..] {
        command.visual_group = visual_group;
        command.surface_alpha = surface.alpha_factor();
        if !surface.alpha_is_identity() { command.opaque_regions.clear(); }
    }
}

fn push_egl_render_plan(
    vertices: &mut Vec<EglTexturedVertex>,
    commands: &mut Vec<EglDrawCommand>,
    width: u32,
    height: u32,
    surface: &RenderableSurface,
    render_plan: compositor::SurfaceRenderPlan,
    framebuffer_origin: OutputFramebufferOrigin,
) {
    let uv = EglUvRect::from_surface_uv_quad(render_plan.content_uv);
    let sampling = surface_sampling_for_plan(
        surface.buffer_size().width,
        surface.buffer_size().height,
        render_plan.content_target.x(),
        render_plan.content_target.y(),
        render_plan.content_target.width(),
        render_plan.content_target.height(),
        uv,
    );
    push_draw_command_with_uv(
        vertices,
        commands,
        EglDrawLayer::Surface(surface.surface_id),
        EglRect::new(
            render_plan.content_target.x() as f32,
            render_plan.content_target.y() as f32,
            render_plan.content_target.width() as f32,
            render_plan.content_target.height() as f32,
        ),
        uv,
        sampling,
        width,
        height,
        framebuffer_origin,
    );
    if let Some(command) = commands.last_mut()
        && command.layer == EglDrawLayer::Surface(surface.surface_id)
    {
        command.opaque_regions = opaque_region_output_rects(surface, render_plan);
    }
}

fn opaque_region_output_rects(
    surface: &RenderableSurface,
    render_plan: compositor::SurfaceRenderPlan,
) -> Vec<EglRect> {
    opaque_regions_for_targets(
        surface,
        render_plan.visual_target,
        render_plan.content_target,
    )
}

fn opaque_regions_for_targets(
    surface: &RenderableSurface,
    visual: compositor::SurfaceTargetRect,
    content: compositor::SurfaceTargetRect,
) -> Vec<EglRect> {
    match surface.opaque_region_ref() {
        SurfaceOpaqueRegion::None => Vec::new(),
        SurfaceOpaqueRegion::Full => vec![egl_rect_from_target(content)],
        SurfaceOpaqueRegion::Partial(rects) => rects
            .iter()
            .filter_map(|rect| map_opaque_rect_to_output(surface, visual, content, *rect))
            .collect(),
    }
}

fn egl_rect_from_target(target: compositor::SurfaceTargetRect) -> EglRect {
    EglRect::new(
        target.x() as f32,
        target.y() as f32,
        target.width() as f32,
        target.height() as f32,
    )
}

fn map_opaque_rect_to_output(
    surface: &RenderableSurface,
    visual: compositor::SurfaceTargetRect,
    clip: compositor::SurfaceTargetRect,
    opaque: SurfaceOpaqueRect,
) -> Option<EglRect> {
    if surface.width == 0 || surface.height == 0 {
        return None;
    }
    let logical_x = f64::from(opaque.x());
    let logical_y = f64::from(opaque.y());
    let logical_right = logical_x + f64::from(opaque.width());
    let logical_bottom = logical_y + f64::from(opaque.height());
    let scale_x = f64::from(visual.width()) / f64::from(surface.width);
    let scale_y = f64::from(visual.height()) / f64::from(surface.height);
    let left = f64::from(visual.x()) + logical_x * scale_x;
    let top = f64::from(visual.y()) + logical_y * scale_y;
    let right = f64::from(visual.x()) + logical_right * scale_x;
    let bottom = f64::from(visual.y()) + logical_bottom * scale_y;
    let clipped_left = left.max(f64::from(clip.x()));
    let clipped_top = top.max(f64::from(clip.y()));
    let clipped_right = right.min(f64::from(clip.x()) + f64::from(clip.width()));
    let clipped_bottom = bottom.min(f64::from(clip.y()) + f64::from(clip.height()));
    (clipped_right > clipped_left && clipped_bottom > clipped_top).then_some(EglRect::new(
        clipped_left as f32,
        clipped_top as f32,
        (clipped_right - clipped_left) as f32,
        (clipped_bottom - clipped_top) as f32,
    ))
}
