use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerFrameColor {
    OutputBackground,
    XwaylandBacking,
    Border,
    Titlebar,
    Separator,
}

impl ServerFrameColor {
    pub const ALL: [Self; 5] = [
        Self::OutputBackground,
        Self::XwaylandBacking,
        Self::Border,
        Self::Titlebar,
        Self::Separator,
    ];

    pub const fn pixel(self) -> u32 {
        match self {
            Self::OutputBackground => OUTPUT_BACKGROUND,
            Self::XwaylandBacking => 0xff00_0000,
            Self::Border => SERVER_FRAME_BORDER_COLOR,
            Self::Titlebar => SERVER_FRAME_TITLEBAR_COLOR,
            Self::Separator => SERVER_FRAME_SEPARATOR_COLOR,
        }
    }
}

pub fn xwayland_visual_backing_target(
    surface: &RenderableSurface,
    visual_aperture: Option<&SurfaceVisualAperture>,
) -> Option<SurfaceTargetRect> {
    if surface.render_backend != SurfaceRenderBackend::Xwayland {
        return None;
    }
    let placement = surface.render_placement.unwrap_or(surface.placement);
    (surface.placement.parent_surface_id.is_none()
        && placement.root_mode == RootPlacementMode::Absolute)
        .then_some(())
        .and(visual_aperture)
        .map(SurfaceVisualAperture::bounds)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerFrameRect {
    pub color: ServerFrameColor,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceTargetRect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl SurfaceTargetRect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn x(self) -> i32 {
        self.x
    }

    pub const fn y(self) -> i32 {
        self.y
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }

    pub fn intersects(self, other: Self) -> bool {
        self.intersection(other).is_some()
    }

    pub fn intersection(self, other: Self) -> Option<Self> {
        let left = i64::from(self.x).max(i64::from(other.x));
        let top = i64::from(self.y).max(i64::from(other.y));
        let right = i64::from(self.right()).min(i64::from(other.right()));
        let bottom = i64::from(self.bottom()).min(i64::from(other.bottom()));
        (right > left && bottom > top).then_some(Self::new(
            i32::try_from(left).unwrap_or(if left.is_negative() {
                i32::MIN
            } else {
                i32::MAX
            }),
            i32::try_from(top).unwrap_or(if top.is_negative() {
                i32::MIN
            } else {
                i32::MAX
            }),
            u32::try_from(right.saturating_sub(left)).unwrap_or(u32::MAX),
            u32::try_from(bottom.saturating_sub(top)).unwrap_or(u32::MAX),
        ))
    }

    pub fn union(self, other: Self) -> Self {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = i64::from(self.right()).max(i64::from(other.right()));
        let bottom = i64::from(self.bottom()).max(i64::from(other.bottom()));
        Self::new(
            left,
            top,
            u32::try_from(right.saturating_sub(i64::from(left))).unwrap_or(u32::MAX),
            u32::try_from(bottom.saturating_sub(i64::from(top))).unwrap_or(u32::MAX),
        )
    }

    pub(super) fn right(self) -> i32 {
        self.x
            .saturating_add(i32::try_from(self.width).unwrap_or(i32::MAX))
    }

    pub(super) fn bottom(self) -> i32 {
        self.y
            .saturating_add(i32::try_from(self.height).unwrap_or(i32::MAX))
    }

    fn right_i32(self) -> i32 {
        self.right()
    }

    fn bottom_i32(self) -> i32 {
        self.bottom()
    }

    pub(super) const fn output_rect(self) -> OutputRect {
        OutputRect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceVisualAperture {
    pub(super) logical_target: SurfaceTargetRect,
    pub(super) committed_content_target: Option<SurfaceTargetRect>,
    pub(super) committed_extent_regions: Vec<SurfaceTargetRect>,
}

impl SurfaceVisualAperture {
    pub fn logical_only(logical_target: SurfaceTargetRect) -> Self {
        Self {
            logical_target,
            committed_content_target: Some(logical_target),
            committed_extent_regions: Vec::new(),
        }
    }

    pub fn for_root_window_preview(
        root_origin: (i32, i32),
        root_buffer: BufferSize,
        visual_extents: (u32, u32, u32, u32),
        logical_target: SurfaceTargetRect,
    ) -> Self {
        let buffer_rect = SurfaceTargetRect::new(
            root_origin.0,
            root_origin.1,
            root_buffer.width,
            root_buffer.height,
        );
        let committed_rect = SurfaceTargetRect::new(
            root_origin
                .0
                .saturating_add(i32::try_from(visual_extents.0).unwrap_or(i32::MAX)),
            root_origin
                .1
                .saturating_add(i32::try_from(visual_extents.1).unwrap_or(i32::MAX)),
            root_buffer
                .width
                .saturating_sub(visual_extents.0)
                .saturating_sub(visual_extents.2),
            root_buffer
                .height
                .saturating_sub(visual_extents.1)
                .saturating_sub(visual_extents.3),
        );
        let committed_content_target = buffer_rect
            .intersection(committed_rect)
            .and_then(|rect| rect.intersection(logical_target));
        let committed_extent_regions = subtract_rect_from_rect(buffer_rect, committed_rect)
            .into_iter()
            .flat_map(|region| subtract_rect_from_rect(region, logical_target))
            .collect();
        Self {
            logical_target,
            committed_content_target,
            committed_extent_regions,
        }
    }

    /// Drops the parts of the committed extents (client-drawn shadow) that lie
    /// outside `bounds`.
    pub fn with_extents_within(mut self, bounds: SurfaceTargetRect) -> Self {
        self.committed_extent_regions = self
            .committed_extent_regions
            .into_iter()
            .filter_map(|region| region.intersection(bounds))
            .collect();
        self
    }

    pub const fn logical_target(&self) -> SurfaceTargetRect {
        self.logical_target
    }

    pub const fn x(&self) -> i32 {
        self.logical_target.x()
    }

    pub const fn y(&self) -> i32 {
        self.logical_target.y()
    }

    pub const fn width(&self) -> u32 {
        self.logical_target.width()
    }

    pub const fn height(&self) -> u32 {
        self.logical_target.height()
    }

    pub const fn committed_content_target(&self) -> Option<SurfaceTargetRect> {
        self.committed_content_target
    }

    pub fn committed_extent_regions(&self) -> &[SurfaceTargetRect] {
        &self.committed_extent_regions
    }

    pub fn content_regions(&self) -> Vec<SurfaceTargetRect> {
        self.committed_content_target
            .into_iter()
            .chain(self.committed_extent_regions.iter().copied())
            .collect()
    }

    pub fn bounds(&self) -> SurfaceTargetRect {
        self.content_regions()
            .into_iter()
            .chain(std::iter::once(self.logical_target))
            .reduce(SurfaceTargetRect::union)
            .unwrap_or(self.logical_target)
    }

    pub fn map_logical(self, root_clip_base: (i32, i32), output_scale: f64) -> Self {
        let map = |rect: SurfaceTargetRect| {
            render_space_rect_from_logical(
                (
                    root_clip_base.0.saturating_add(rect.x()),
                    root_clip_base.1.saturating_add(rect.y()),
                ),
                rect.width(),
                rect.height(),
                output_scale,
            )
        };
        Self {
            logical_target: map(self.logical_target),
            committed_content_target: self.committed_content_target.map(map),
            committed_extent_regions: self.committed_extent_regions.into_iter().map(map).collect(),
        }
    }
}

fn subtract_rect_from_rect(
    source: SurfaceTargetRect,
    excluded: SurfaceTargetRect,
) -> Vec<SurfaceTargetRect> {
    let Some(intersection) = source.intersection(excluded) else {
        return vec![source];
    };
    let mut pieces = Vec::with_capacity(4);
    if source.y() < intersection.y() {
        pieces.push(SurfaceTargetRect::new(
            source.x(),
            source.y(),
            source.width(),
            u32::try_from(i64::from(intersection.y()) - i64::from(source.y())).unwrap_or(u32::MAX),
        ));
    }
    if intersection.bottom() < source.bottom() {
        pieces.push(SurfaceTargetRect::new(
            source.x(),
            intersection.bottom_i32(),
            source.width(),
            u32::try_from(source.bottom() - intersection.bottom()).unwrap_or(u32::MAX),
        ));
    }
    let middle_top = intersection.y();
    let middle_bottom = intersection.bottom_i32();
    if source.x() < intersection.x() {
        pieces.push(SurfaceTargetRect::new(
            source.x(),
            middle_top,
            u32::try_from(i64::from(intersection.x()) - i64::from(source.x())).unwrap_or(u32::MAX),
            u32::try_from(i64::from(middle_bottom) - i64::from(middle_top)).unwrap_or(u32::MAX),
        ));
    }
    if intersection.right_i32() < source.right_i32() {
        pieces.push(SurfaceTargetRect::new(
            intersection.right_i32(),
            middle_top,
            u32::try_from(source.right() - intersection.right()).unwrap_or(u32::MAX),
            u32::try_from(i64::from(middle_bottom) - i64::from(middle_top)).unwrap_or(u32::MAX),
        ));
    }
    pieces
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceRenderPlan {
    pub visual_target: SurfaceTargetRect,
    pub content_target: SurfaceTargetRect,
    pub content_uv: SurfaceUvQuad,
    pub mapping: Option<SurfaceBufferMapping>,
    pub clip: Option<SurfaceTargetRect>,
}

pub fn surface_render_plan(
    surface: &RenderableSurface,
    visual_target: SurfaceTargetRect,
) -> SurfaceRenderPlan {
    let visual_aperture = surface.visual_clip.as_ref();
    surface_render_plans_with_aperture(surface, visual_target, visual_aperture)
        .into_iter()
        .next()
        .unwrap_or_else(|| SurfaceRenderPlan {
            visual_target,
            content_target: SurfaceTargetRect::new(visual_target.x(), visual_target.y(), 0, 0),
            content_uv: SurfaceUvQuad::FULL,
            mapping: None,
            clip: visual_aperture.map(SurfaceVisualAperture::logical_target),
        })
}

pub fn surface_render_plans_with_aperture(
    surface: &RenderableSurface,
    visual_target: SurfaceTargetRect,
    visual_aperture: Option<&SurfaceVisualAperture>,
) -> Vec<SurfaceRenderPlan> {
    match visual_aperture {
        Some(aperture) => aperture
            .content_regions()
            .into_iter()
            .map(|clip| surface_render_plan_with_clip(surface, visual_target, Some(clip)))
            .filter(|plan| plan.content_target.width() > 0 && plan.content_target.height() > 0)
            .collect(),
        None => vec![surface_render_plan_with_clip(surface, visual_target, None)],
    }
}

pub fn surface_render_plan_with_clip(
    surface: &RenderableSurface,
    visual_target: SurfaceTargetRect,
    visual_clip: Option<SurfaceTargetRect>,
) -> SurfaceRenderPlan {
    let mapping = surface_buffer_mapping(surface);
    let content_uv = mapping
        .and_then(SurfaceBufferMapping::source_uv_quad)
        .unwrap_or(SurfaceUvQuad::FULL);
    // Edge extension relies on CLAMP_TO_EDGE at the texture border. A
    // viewport source ends inside the buffer, and Chromium leaves stale
    // pixels of older frames past it, so such content is stretched instead
    // of extended.
    let max_extent = if surface.viewport_source.is_some() {
        1.0
    } else {
        f32::INFINITY
    };
    let mut content_target = visual_target;
    let content_uv = match surface.content_uv_extent {
        Some(extent) if extent.width.is_finite() && extent.height.is_finite() => {
            let width = extent.width.max(0.0);
            let height = extent.height.max(0.0);
            if !extent.edge_extend && (width > 1.0 || height > 1.0) {
                // Without edge extension the content keeps its natural size
                // and the rest of the target stays uncovered.
                let covered = |extent: u32, fraction: f32| {
                    if fraction > 1.0 {
                        (extent as f32 / fraction).round() as u32
                    } else {
                        extent
                    }
                };
                content_target = SurfaceTargetRect::new(
                    visual_target.x(),
                    visual_target.y(),
                    covered(visual_target.width(), width),
                    covered(visual_target.height(), height),
                );
            }
            let max_extent = if extent.edge_extend { max_extent } else { 1.0 };
            content_uv.sub_quad(0.0, 0.0, width.min(max_extent), height.min(max_extent))
        }
        _ => content_uv,
    };
    let mut plan = SurfaceRenderPlan {
        visual_target,
        content_target,
        content_uv,
        mapping,
        clip: visual_clip,
    };
    if let Some(clip) = visual_clip {
        plan = clip_surface_render_plan(plan, clip);
    }
    plan
}

pub(super) fn surface_buffer_mapping(surface: &RenderableSurface) -> Option<SurfaceBufferMapping> {
    SurfaceBufferMapping::new(
        surface.buffer_size(),
        surface.buffer_scale,
        surface.buffer_transform,
        surface.viewport_source.map(|source| {
            SurfaceGeometryRect::new(source.x, source.y, source.width, source.height)
        }),
        surface.viewport_destination,
    )
    .ok()
}

pub fn clip_surface_render_plan(
    plan: SurfaceRenderPlan,
    clip: SurfaceTargetRect,
) -> SurfaceRenderPlan {
    let Some(intersection) = plan
        .content_target
        .output_rect()
        .intersection(clip.output_rect())
    else {
        return SurfaceRenderPlan {
            content_target: SurfaceTargetRect {
                x: plan.content_target.x,
                y: plan.content_target.y,
                width: 0,
                height: 0,
            },
            ..plan
        };
    };
    let target = SurfaceTargetRect {
        x: intersection.x,
        y: intersection.y,
        width: intersection.width,
        height: intersection.height,
    };
    let original = plan.content_target;
    let left_trim = (target.x - original.x) as f32 / original.width.max(1) as f32;
    let top_trim = (target.y - original.y) as f32 / original.height.max(1) as f32;
    let right_trim = (original.right() - target.right()) as f32 / original.width.max(1) as f32;
    let bottom_trim = (original.bottom() - target.bottom()) as f32 / original.height.max(1) as f32;
    SurfaceRenderPlan {
        content_target: target,
        content_uv: plan.content_uv.sub_quad(
            left_trim.clamp(0.0, 1.0),
            top_trim.clamp(0.0, 1.0),
            (1.0 - right_trim).clamp(0.0, 1.0),
            (1.0 - bottom_trim).clamp(0.0, 1.0),
        ),
        ..plan
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OutputRect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl OutputRect {
    pub(super) const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub(super) fn clipped_to_output(self, output_width: u32, output_height: u32) -> Option<Self> {
        self.intersection(Self::full(output_width, output_height))
    }

    pub(super) fn intersects(self, other: Self) -> bool {
        self.intersection(other).is_some()
    }

    pub(super) fn intersection(self, other: Self) -> Option<Self> {
        let left = self.left().max(other.left());
        let top = self.top().max(other.top());
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        (right > left && bottom > top).then_some(Self {
            x: left.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: top.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            width: (right - left).min(i64::from(u32::MAX)) as u32,
            height: (bottom - top).min(i64::from(u32::MAX)) as u32,
        })
    }

    pub(super) fn left(self) -> i64 {
        i64::from(self.x)
    }

    pub(super) fn top(self) -> i64 {
        i64::from(self.y)
    }

    pub(super) fn right(self) -> i64 {
        self.left().saturating_add(i64::from(self.width))
    }

    pub(super) fn bottom(self) -> i64 {
        self.top().saturating_add(i64::from(self.height))
    }

    pub(super) fn pixels(self) -> u64 {
        u64::from(self.width).saturating_mul(u64::from(self.height))
    }

    pub(super) fn union(self, other: Self) -> Self {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self {
            x: left,
            y: top,
            width: u32::try_from(right.saturating_sub(i64::from(left))).unwrap_or(u32::MAX),
            height: u32::try_from(bottom.saturating_sub(i64::from(top))).unwrap_or(u32::MAX),
        }
    }
}

pub(super) fn presentation_clip_output_rect(
    clip: PresentationClipRect,
    output_scale: f64,
) -> OutputRect {
    let scale = normalized_output_scale(output_scale);
    let left = saturating_i32_from_f64((clip.x() * scale).floor());
    let top = saturating_i32_from_f64((clip.y() * scale).floor());
    let right = saturating_i32_from_f64(((clip.x() + clip.width()) * scale).ceil());
    let bottom = saturating_i32_from_f64(((clip.y() + clip.height()) * scale).ceil());
    OutputRect {
        x: left,
        y: top,
        width: (i64::from(right) - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32,
        height: (i64::from(bottom) - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32,
    }
}

pub(super) fn coalesce_output_rects(rects: Vec<OutputRect>) -> Vec<OutputRect> {
    let mut coalesced = Vec::<OutputRect>::new();
    'next_rect: for rect in rects {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let mut pending = rect;
        let mut index = 0;
        while index < coalesced.len() {
            let existing = coalesced[index];
            let union = existing.union(pending);
            let separate_pixels = existing.pixels().saturating_add(pending.pixels());
            if union.pixels() <= separate_pixels {
                pending = union;
                coalesced.swap_remove(index);
                index = 0;
                continue;
            }
            if existing == pending {
                continue 'next_rect;
            }
            index += 1;
        }
        coalesced.push(pending);
    }
    coalesced
}
