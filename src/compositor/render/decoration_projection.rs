use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecorationSceneSnapshot {
    pub(super) scene_node_id: SceneNodeId,
    pub(super) window_id: WindowId,
    pub(super) root_surface_id: u32,
    pub(super) bounds: DecorationRect,
    visual_signature: u64,
}

impl DecorationSceneSnapshot {
    #[expect(
        clippy::too_many_arguments,
        reason = "explicit decoration snapshot construction keeps its identity and visual fields together"
    )]
    pub fn from_bounds_with_scene_node(
        scene_node_id: SceneNodeId,
        window_id: WindowId,
        root_surface_id: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        visual_signature: u64,
    ) -> Self {
        Self {
            scene_node_id,
            window_id,
            root_surface_id,
            bounds: DecorationRect::new(x, y, width, height),
            visual_signature,
        }
    }

    #[doc(hidden)]
    pub fn from_bounds(
        window_id: WindowId,
        root_surface_id: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        visual_signature: u64,
    ) -> Self {
        Self::from_bounds_with_scene_node(
            SceneNodeId::from_raw(u64::from(root_surface_id).max(1))
                .expect("test decoration scene node"),
            window_id,
            root_surface_id,
            x,
            y,
            width,
            height,
            visual_signature,
        )
    }

    pub fn scene_node_id(&self) -> SceneNodeId {
        self.scene_node_id
    }

    pub fn identity(&self) -> (WindowId, u32) {
        (self.window_id, self.root_surface_id)
    }

    pub fn bounds(&self) -> (i32, i32, u32, u32) {
        (
            self.bounds.x,
            self.bounds.y,
            self.bounds.width,
            self.bounds.height,
        )
    }

    pub fn visual_signature(&self) -> u64 {
        self.visual_signature
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecorationRenderInstance {
    pub(crate) plan: DecorationRenderPlan,
    pub(crate) origin_x: i32,
    pub(crate) origin_y: i32,
    pub(crate) window_id: WindowId,
    pub(crate) root_surface_id: u32,
    pub(crate) scene_node_id: SceneNodeId,
}

impl DecorationRenderInstance {
    pub fn primitives(&self) -> &[DecorationRenderPrimitive] {
        &self.plan.primitives
    }

    pub fn origin(&self) -> (i32, i32) {
        (self.origin_x, self.origin_y)
    }

    /// Return a frame-local decoration shifted in logical output coordinates.
    /// This preserves any ordinary window presentation already applied to the
    /// decoration and leaves its canonical render plan untouched.
    pub fn translated_by_logical_offset(&self, x: f64, y: f64) -> Self {
        let mut translated = self.clone();
        translated.origin_x = translated.origin_x.saturating_add(x.round() as i32);
        translated.origin_y = translated.origin_y.saturating_add(y.round() as i32);
        translated
    }

    pub const fn root_surface_id(&self) -> u32 {
        self.root_surface_id
    }

    pub const fn scene_node_id(&self) -> SceneNodeId {
        self.scene_node_id
    }

    pub fn scene_snapshot(&self) -> DecorationSceneSnapshot {
        DecorationSceneSnapshot::from_bounds_with_scene_node(
            self.scene_node_id,
            self.window_id,
            self.root_surface_id,
            self.origin_x.saturating_add(self.plan.layout.outer.x),
            self.origin_y.saturating_add(self.plan.layout.outer.y),
            self.plan.layout.outer.width,
            self.plan.layout.outer.height,
            self.plan.visual_signature(),
        )
    }

    #[cfg(test)]
    pub(crate) fn test_solid(
        window_id: WindowId,
        root_surface_id: u32,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        color: [u8; 4],
    ) -> Self {
        let outer = DecorationRect::new(0, 0, width, height);
        let layout = crate::compositor::decoration::layout::DecorationLayout {
            outer,
            client: outer,
            titlebar: outer,
            title_safe: outer,
            resize_input: outer,
            visible_border: Vec::new(),
            buttons: Vec::new(),
            extents: Default::default(),
        };
        Self {
            plan: DecorationRenderPlan {
                layout,
                primitives: vec![DecorationRenderPrimitive::SolidRect { rect: outer, color }],
                theme_generation: 1,
            },
            origin_x,
            origin_y,
            window_id,
            root_surface_id,
            scene_node_id: SceneNodeId::from_raw(window_id.get().max(1))
                .expect("test decoration scene node"),
        }
    }

    /// Return a frame-local decoration projection without mutating the
    /// canonical decoration plan. The same group transform used for client
    /// surfaces is applied to every SSD primitive and its scene bounds.
    pub fn with_presentation_transform(
        &self,
        transform: PresentationGroupTransform,
    ) -> Option<Self> {
        self.with_mapped_presentation_transform(transform, map_decoration_point)
    }

    /// Scale the whole decoration with an overview thumbnail, including its
    /// titlebar and buttons. Ordinary resizing keeps using real chrome sizes.
    pub fn with_overview_presentation_transform(
        &self,
        transform: PresentationGroupTransform,
    ) -> Option<Self> {
        self.with_mapped_presentation_transform(transform, PresentationGroupTransform::map_point)
    }

    fn with_mapped_presentation_transform(
        &self,
        transform: PresentationGroupTransform,
        map_point: fn(PresentationGroupTransform, (f64, f64)) -> (f64, f64),
    ) -> Option<Self> {
        let mapped_origin = map_point(
            transform,
            (f64::from(self.origin_x), f64::from(self.origin_y)),
        );
        let mapped_origin = (
            saturating_i32_from_f64(mapped_origin.0.floor()),
            saturating_i32_from_f64(mapped_origin.1.floor()),
        );
        let map_rect = |rect: DecorationRect| {
            map_decoration_rect(
                transform,
                (self.origin_x, self.origin_y),
                rect,
                mapped_origin,
                map_point,
            )
        };
        let mut plan = self.plan.clone();
        plan.layout.outer = map_rect(plan.layout.outer)?;
        for primitive in &mut plan.primitives {
            match primitive {
                DecorationRenderPrimitive::SolidRect { rect, .. }
                | DecorationRenderPrimitive::Image { rect, .. } => {
                    *rect = map_rect(*rect)?;
                }
                DecorationRenderPrimitive::Text { rect, clip, .. } => {
                    *rect = map_rect(*rect)?;
                    *clip = map_rect(*clip)?;
                }
            }
        }
        Some(Self {
            plan,
            origin_x: mapped_origin.0,
            origin_y: mapped_origin.1,
            window_id: self.window_id,
            root_surface_id: self.root_surface_id,
            scene_node_id: self.scene_node_id,
        })
    }
}

#[allow(dead_code)] // Used by the native-output presentation projection.
fn map_decoration_rect(
    transform: PresentationGroupTransform,
    origin: (i32, i32),
    rect: DecorationRect,
    mapped_origin: (i32, i32),
    map_point: fn(PresentationGroupTransform, (f64, f64)) -> (f64, f64),
) -> Option<DecorationRect> {
    let canonical = PresentationRect::new(
        f64::from(origin.0.saturating_add(rect.x)),
        f64::from(origin.1.saturating_add(rect.y)),
        f64::from(rect.width),
        f64::from(rect.height),
    )?;
    let (left, top) = map_point(transform, (canonical.x(), canonical.y()));
    let (right, bottom) = map_point(
        transform,
        (
            canonical.x() + canonical.width(),
            canonical.y() + canonical.height(),
        ),
    );
    let left = left.floor();
    let top = top.floor();
    let right = right.ceil().max(left);
    let bottom = bottom.ceil().max(top);
    let width = (right - left).max(1.0).min(f64::from(u32::MAX));
    let height = (bottom - top).max(1.0).min(f64::from(u32::MAX));
    Some(DecorationRect::new(
        saturating_i32_from_f64(left - f64::from(mapped_origin.0)),
        saturating_i32_from_f64(top - f64::from(mapped_origin.1)),
        width as u32,
        height as u32,
    ))
}

/// Maps a decoration point onto the animated window box without scaling
/// decoration thickness. Each coordinate keeps its distance to the nearer
/// edge of the window box, so titlebars and borders keep their real size
/// and only stretch along the edge they follow.
#[allow(dead_code)] // Used by the native-output presentation projection.
fn map_decoration_point(transform: PresentationGroupTransform, point: (f64, f64)) -> (f64, f64) {
    let canonical = transform.canonical_rect;
    let presented = transform.presented_rect;
    (
        map_edge_anchored(
            point.0,
            canonical.x(),
            canonical.width(),
            presented.x(),
            presented.width(),
        ),
        map_edge_anchored(
            point.1,
            canonical.y(),
            canonical.height(),
            presented.y(),
            presented.height(),
        ),
    )
}

fn map_edge_anchored(
    value: f64,
    canonical_start: f64,
    canonical_length: f64,
    presented_start: f64,
    presented_length: f64,
) -> f64 {
    if value <= canonical_start + canonical_length / 2.0 {
        presented_start + (value - canonical_start)
    } else {
        presented_start + presented_length - (canonical_start + canonical_length - value)
    }
}

#[allow(dead_code)] // Used by the native-output presentation projection.
pub(super) fn saturating_i32_from_f64(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    value.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}
