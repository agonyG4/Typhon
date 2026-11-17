use crate::animation_control::AnimationEffect;
use crate::compositor::{PresentationRetainedVisualPayloadId, ResolvedEffectScene};
use crate::core::WindowId;
use crate::presentation_animation::{
    AnimationTime, PresentationRect, PresentationRetainedVisualIdentity,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// macOS Genie runs roughly 0.4-0.5 s; the longer timeline lets the curve and
/// slide phases overlap without a fast, hard-to-follow final dive.
pub const ASTREA_LAMP_BASE_DURATION_MS: u64 = 400;
/// Shape-factor range kept for visual-group identity; the funnel S-curve itself
/// is shape independent.
pub const ASTREA_LAMP_INITIAL_SHAPE_FACTOR: f64 = 0.20;
pub const ASTREA_LAMP_MAX_SHAPE_FACTOR: f64 = 0.80;
/// The curve phase (side edges bending into S-curves) ends here, in raw
/// lifecycle-progress space.
pub const ASTREA_LAMP_CONTRACTION_END: f64 = 0.45;
/// The far (top for a bottom dock) edge slides over `[START, END]`.
pub const ASTREA_LAMP_TRANSLATION_START: f64 = 0.15;
pub const ASTREA_LAMP_TRANSLATION_END: f64 = 1.0;
/// The near edge leads the far edge: it slides over `[START, END]`.
pub const ASTREA_LAMP_NEAR_TRANSLATION_START: f64 = 0.0;
pub const ASTREA_LAMP_NEAR_TRANSLATION_END: f64 = 0.55;
/// Overlap retreat completes in raw lifecycle-progress space.
pub const ASTREA_LAMP_RETREAT_END: f64 = 0.30;
/// Thickness of the legacy sink rectangle kept in the visual group identity.
pub const ASTREA_LAMP_SINK_THICKNESS: f64 = 1.0;
/// Fully opaque until here, then a smooth fade to zero at progress 1.
pub const ASTREA_LAMP_FINAL_OPACITY_START: f64 = 0.9;
/// Shortest funnel, as a share of the window's extent along the movement
/// axis, used when the window sits close to (or over) the Dock.
pub const ASTREA_LAMP_MIN_FUNNEL_SPAN: f64 = 0.4;
const MAX_LIFECYCLE_RENDER_EVIDENCE_ENTRIES: usize = 65_536;
const MAX_LIFECYCLE_RENDER_FALLBACK_ENTRIES: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleDirection {
    Minimize,
    Restore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleEffectKind {
    Lamp,
    Squash,
}

impl LifecycleEffectKind {
    pub(crate) const fn from_animation_effect(effect: AnimationEffect) -> Option<Self> {
        match effect {
            AnimationEffect::MinimizeLamp => Some(Self::Lamp),
            AnimationEffect::MinimizeSquash => Some(Self::Squash),
            _ => None,
        }
    }

    const fn base_duration_ms(self) -> u64 {
        match self {
            Self::Lamp => ASTREA_LAMP_BASE_DURATION_MS,
            Self::Squash => crate::window_lifecycle_squash::MINIMIZE_SQUASH_BASE_DURATION_MS,
        }
    }
}

impl LifecycleDirection {
    const fn target_progress(self) -> f64 {
        match self {
            Self::Minimize => 1.0,
            Self::Restore => 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleVisualSourceKind {
    NoOwnedEffects,
    ResolvedOwnedEffects,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleTargetProvenance {
    DockPublished,
    RememberedDestination,
    PointerFallback,
    OutputFallback,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedLifecycleTarget {
    pub rect: PresentationRect,
    pub provenance: LifecycleTargetProvenance,
}

const LIFECYCLE_FALLBACK_TARGET_SIZE: f64 = 20.0;
const LIFECYCLE_FALLBACK_BOTTOM_MARGIN: f64 = 12.0;
const MAX_PUBLISHED_LIFECYCLE_ANCHOR_DIMENSION: f64 = 16_384.0;

/// Resolve one lifecycle destination. A published Dock rectangle stays exact;
/// synthetic targets are positive-sized and clipped to this output's viewport.
pub fn resolve_lifecycle_target(
    dock_anchor: Option<PresentationRect>,
    remembered: Option<ResolvedLifecycleTarget>,
    presented_window: PresentationRect,
    pointer: Option<(f64, f64)>,
    output_width: u32,
    output_height: u32,
) -> Option<ResolvedLifecycleTarget> {
    if let Some(rect) = dock_anchor.filter(|rect| {
        rect.width() <= MAX_PUBLISHED_LIFECYCLE_ANCHOR_DIMENSION
            && rect.height() <= MAX_PUBLISHED_LIFECYCLE_ANCHOR_DIMENSION
    }) {
        return Some(ResolvedLifecycleTarget {
            rect,
            provenance: LifecycleTargetProvenance::DockPublished,
        });
    }
    if let Some(target) = remembered {
        return Some(ResolvedLifecycleTarget {
            rect: target.rect,
            provenance: LifecycleTargetProvenance::RememberedDestination,
        });
    }

    let width = f64::from(output_width);
    let height = f64::from(output_height);
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let target_width = LIFECYCLE_FALLBACK_TARGET_SIZE.min(width);
    let target_height = LIFECYCLE_FALLBACK_TARGET_SIZE.min(height);
    let output_fallback = || {
        let bottom_margin = LIFECYCLE_FALLBACK_BOTTOM_MARGIN.min(height - target_height);
        PresentationRect::new(
            (width - target_width) * 0.5,
            height - target_height - bottom_margin,
            target_width,
            target_height,
        )
        .map(|rect| ResolvedLifecycleTarget {
            rect,
            provenance: LifecycleTargetProvenance::OutputFallback,
        })
    };

    let Some((pointer_x, pointer_y)) = pointer.filter(|(x, y)| {
        x.is_finite() && y.is_finite() && *x >= 0.0 && *x < width && *y >= 0.0 && *y < height
    }) else {
        return output_fallback();
    };
    let left = presented_window.x();
    let top = presented_window.y();
    let right = left + presented_window.width();
    let bottom = top + presented_window.height();
    if !right.is_finite() || !bottom.is_finite() {
        return None;
    }
    let point =
        if pointer_x >= left && pointer_x <= right && pointer_y >= top && pointer_y <= bottom {
            let distances = [
                (pointer_y - top, (pointer_x, top)),
                (right - pointer_x, (right, pointer_y)),
                (bottom - pointer_y, (pointer_x, bottom)),
                (pointer_x - left, (left, pointer_y)),
            ];
            distances
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, point)| point)?
        } else {
            (pointer_x.clamp(left, right), pointer_y.clamp(top, bottom))
        };
    if !point.0.is_finite() || !point.1.is_finite() {
        return None;
    }
    let x = (point.0 - target_width * 0.5).clamp(0.0, width - target_width);
    let y = (point.1 - target_height * 0.5).clamp(0.0, height - target_height);
    PresentationRect::new(x, y, target_width, target_height).map(|rect| ResolvedLifecycleTarget {
        rect,
        provenance: LifecycleTargetProvenance::PointerFallback,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LampDirection {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LifecycleVisualGroup {
    pub canonical_client_rect: PresentationRect,
    pub canonical_visual_rect: PresentationRect,
    pub presented_source_client_rect: PresentationRect,
    pub presented_source_visual_rect: PresentationRect,
    pub anchor_rect: PresentationRect,
    pub anchor_provenance: LifecycleTargetProvenance,
    pub portal_rect: PresentationRect,
    pub sink_rect: PresentationRect,
    pub lamp_direction: LampDirection,
    pub shape_factor: f64,
    pub bump_distance: f64,
}

impl LifecycleVisualGroup {
    pub fn from_effect_bounds(
        effect: LifecycleEffectKind,
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        anchor_rect: PresentationRect,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        Self::from_resolved_effect_bounds(
            effect,
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            ResolvedLifecycleTarget {
                rect: anchor_rect,
                provenance: LifecycleTargetProvenance::DockPublished,
            },
            output_width,
            output_height,
        )
    }

    pub fn from_resolved_effect_bounds(
        effect: LifecycleEffectKind,
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        target: ResolvedLifecycleTarget,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        match effect {
            LifecycleEffectKind::Lamp => Self::from_bounds_with_target(
                canonical_client_rect,
                canonical_visual_rect,
                presented_source_client_rect,
                target,
                output_width,
                output_height,
            ),
            LifecycleEffectKind::Squash => Self::from_squash_bounds(
                canonical_client_rect,
                canonical_visual_rect,
                presented_source_client_rect,
                target,
                output_width,
                output_height,
            ),
        }
    }

    pub fn from_resolved_effect_bounds_with_source_visual_rect(
        effect: LifecycleEffectKind,
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        presented_source_visual_rect: PresentationRect,
        target: ResolvedLifecycleTarget,
        output_size: (u32, u32),
    ) -> Option<Self> {
        let (output_width, output_height) = output_size;
        if !valid_lamp_rects(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
        ) || !valid_rect(presented_source_visual_rect)
            || !valid_rect(target.rect)
        {
            return None;
        }
        let mut group = Self::from_resolved_effect_bounds(
            effect,
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            target,
            output_width,
            output_height,
        )?;
        group.presented_source_visual_rect = presented_source_visual_rect;
        group.lamp_direction = infer_lamp_direction(
            presented_source_visual_rect,
            target.rect,
            output_width,
            output_height,
        );
        if effect == LifecycleEffectKind::Lamp {
            group.portal_rect = lamp_portal_rect(
                presented_source_visual_rect,
                target.rect,
                group.lamp_direction,
            )?;
            group.sink_rect = lamp_sink_rect(
                target.rect,
                group.portal_rect,
                group.lamp_direction,
                ASTREA_LAMP_SINK_THICKNESS,
            )?;
            group.shape_factor = lamp_shape_factor(
                presented_source_visual_rect,
                target.rect,
                group.lamp_direction,
            );
            group.bump_distance = lamp_bump_distance(
                presented_source_visual_rect,
                target.rect,
                group.lamp_direction,
            );
        }
        Some(group)
    }

    fn from_squash_bounds(
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        target: ResolvedLifecycleTarget,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        if !valid_lamp_rects(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
        ) || !valid_rect(target.rect)
        {
            return None;
        }
        let presented_source_visual_rect = presented_visual_rect(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
        )?;
        Some(Self {
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            presented_source_visual_rect,
            anchor_rect: target.rect,
            anchor_provenance: target.provenance,
            // These Lamp-only members remain populated so retained payloads
            // share one visual-group identity; Squash never consumes them.
            portal_rect: target.rect,
            sink_rect: target.rect,
            lamp_direction: infer_lamp_direction(
                presented_source_visual_rect,
                target.rect,
                output_width,
                output_height,
            ),
            shape_factor: 0.0,
            bump_distance: 0.0,
        })
    }

    pub fn from_bounds(
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        anchor_rect: PresentationRect,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        Self::from_bounds_with_target(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            ResolvedLifecycleTarget {
                rect: anchor_rect,
                provenance: LifecycleTargetProvenance::DockPublished,
            },
            output_width,
            output_height,
        )
    }

    fn from_bounds_with_target(
        canonical_client_rect: PresentationRect,
        canonical_visual_rect: PresentationRect,
        presented_source_client_rect: PresentationRect,
        target: ResolvedLifecycleTarget,
        output_width: u32,
        output_height: u32,
    ) -> Option<Self> {
        if !valid_lamp_rects(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
        ) || !valid_rect(target.rect)
        {
            return None;
        }
        let presented_source_visual_rect = presented_visual_rect(
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
        )?;
        let lamp_direction = infer_lamp_direction(
            presented_source_visual_rect,
            target.rect,
            output_width,
            output_height,
        );
        let portal_rect =
            lamp_portal_rect(presented_source_visual_rect, target.rect, lamp_direction)?;
        let sink_rect = lamp_sink_rect(
            target.rect,
            portal_rect,
            lamp_direction,
            ASTREA_LAMP_SINK_THICKNESS,
        )?;
        let shape_factor =
            lamp_shape_factor(presented_source_visual_rect, target.rect, lamp_direction);
        let bump_distance =
            lamp_bump_distance(presented_source_visual_rect, target.rect, lamp_direction);
        Some(Self {
            canonical_client_rect,
            canonical_visual_rect,
            presented_source_client_rect,
            presented_source_visual_rect,
            anchor_rect: target.rect,
            anchor_provenance: target.provenance,
            portal_rect,
            sink_rect,
            lamp_direction,
            shape_factor,
            bump_distance,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleVisualSource {
    pub window_id: WindowId,
    pub root_surface_id: u32,
    pub presentation_identity: PresentationRetainedVisualIdentity,
    pub payload_id: PresentationRetainedVisualPayloadId,
    /// Renderer-owned texture identity. This may refer to an earlier settled
    /// minimize payload when a fresh restore reuses its compositor snapshot.
    pub resource_payload_id: PresentationRetainedVisualPayloadId,
    pub kind: LifecycleVisualSourceKind,
    pub effect_scene: Arc<ResolvedEffectScene>,
    pub render_layout: Option<Arc<crate::compositor::FrozenLifecycleRenderLayout>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LifecycleMotionRequest {
    pub(crate) presentation_identity: PresentationRetainedVisualIdentity,
    pub(crate) direction: LifecycleDirection,
    pub(crate) effect: LifecycleEffectKind,
    pub(crate) canonical_opacity: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LifecycleMotionSample {
    pub(crate) presentation_identity: PresentationRetainedVisualIdentity,
    pub(crate) progress: f64,
    pub(crate) effect_opacity: f64,
    pub(crate) effect: LifecycleEffectKind,
    pub(crate) direction: LifecycleDirection,
    pub(crate) mathematically_settled: bool,
}

/// Live compositor painter authority for one retained lifecycle window.
///
/// This metadata is sampled alongside animation motion and is never stored in
/// the retained visual payload, whose contents remain frozen for its lifetime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct LifecyclePainterOrder {
    pub scene_band: u8,
    pub layer_rank: u8,
    pub stack_position: u64,
    pub stable_order: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleWindowSample {
    pub window_id: WindowId,
    pub root_surface_id: u32,
    pub presentation_identity: PresentationRetainedVisualIdentity,
    pub payload_id: PresentationRetainedVisualPayloadId,
    pub painter_order: LifecyclePainterOrder,
    pub visual_group: LifecycleVisualGroup,
    pub visual_source: LifecycleVisualSource,
    pub effect: LifecycleEffectKind,
    pub progress: f64,
    pub effect_opacity: f64,
    pub direction: LifecycleDirection,
    pub mathematically_settled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleSceneSample {
    pub sampled_at: AnimationTime,
    pub samples: Vec<LifecycleWindowSample>,
    /// Resolved visual resources owned by windows that remain minimized.
    pub minimized_visual_resource_payload_ids: Vec<PresentationRetainedVisualPayloadId>,
}

impl LifecycleSceneSample {
    /// Returns Restore roots suppressed from canonical rendering by this exact
    /// authoritative sample. The set is a frame projection, never stored state.
    #[cfg(test)]
    pub(crate) fn restore_suppressed_roots(&self) -> std::collections::HashSet<u32> {
        self.samples
            .iter()
            .filter(|sample| sample.direction == LifecycleDirection::Restore)
            .map(|sample| sample.root_surface_id)
            .collect()
    }

    pub(crate) fn restore_suppresses_root(&self, root_surface_id: u32) -> bool {
        self.samples.iter().any(|sample| {
            sample.root_surface_id == root_surface_id
                && sample.direction == LifecycleDirection::Restore
        })
    }

    pub fn visual_source_for_window(&self, window_id: WindowId) -> Option<&LifecycleVisualSource> {
        self.samples
            .iter()
            .find(|sample| sample.window_id == window_id)
            .map(|sample| &sample.visual_source)
    }

    pub fn visual_source_for_identity(
        &self,
        presentation_identity: PresentationRetainedVisualIdentity,
    ) -> Option<&LifecycleVisualSource> {
        self.samples
            .iter()
            .find(|sample| sample.presentation_identity == presentation_identity)
            .map(|sample| &sample.visual_source)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LifecycleFrameSample {
    pub window_id: WindowId,
    pub root_surface_id: u32,
    pub presentation_identity: PresentationRetainedVisualIdentity,
    pub payload_id: PresentationRetainedVisualPayloadId,
    pub visual_group: LifecycleVisualGroup,
    pub effect: LifecycleEffectKind,
    pub progress: f64,
    pub effect_opacity: f64,
    pub mathematically_settled: bool,
    pub direction: LifecycleDirection,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LifecycleFrameSnapshot {
    pub sampled_at: Option<AnimationTime>,
    pub samples: Vec<LifecycleFrameSample>,
    pub signature: u64,
}

impl LifecycleFrameSnapshot {
    pub fn from_sample(sample: &LifecycleSceneSample) -> Self {
        let samples = sample
            .samples
            .iter()
            .map(|sample| LifecycleFrameSample {
                window_id: sample.window_id,
                root_surface_id: sample.root_surface_id,
                presentation_identity: sample.presentation_identity,
                payload_id: sample.payload_id,
                visual_group: sample.visual_group,
                effect: sample.effect,
                progress: sample.progress,
                effect_opacity: sample.effect_opacity,
                mathematically_settled: sample.mathematically_settled,
                direction: sample.direction,
            })
            .collect::<Vec<_>>();
        let signature = lifecycle_snapshot_signature(&samples);
        Self {
            sampled_at: Some(sample.sampled_at),
            samples,
            signature,
        }
    }

    pub fn qualified_from_sample(
        sample: &LifecycleSceneSample,
        evidence: &LifecycleRenderEvidence,
    ) -> Self {
        let mut snapshot = Self::from_sample(sample);
        snapshot.samples.retain(|sample| {
            evidence.contains(
                sample.presentation_identity,
                sample.payload_id,
                sample.root_surface_id,
            )
        });
        snapshot.refresh_signature();
        snapshot
    }

    pub const fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn contains_visible_non_identity(&self) -> bool {
        self.samples
            .iter()
            .any(|sample| !sample.mathematically_settled && sample.effect_opacity > f64::EPSILON)
    }

    pub fn refresh_signature(&mut self) {
        self.signature = lifecycle_snapshot_signature(&self.samples);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LifecycleRenderEvidenceEntry {
    pub window_id: WindowId,
    pub root_surface_id: u32,
    pub presentation_identity: PresentationRetainedVisualIdentity,
    pub payload_id: PresentationRetainedVisualPayloadId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleRenderEvidence {
    pub consumed: Vec<LifecycleRenderEvidenceEntry>,
}

impl LifecycleRenderEvidence {
    pub fn from_consumed(entries: impl IntoIterator<Item = LifecycleRenderEvidenceEntry>) -> Self {
        let mut evidence = Self::default();
        for entry in entries {
            evidence.record(entry);
        }
        evidence
    }

    pub fn record(&mut self, entry: LifecycleRenderEvidenceEntry) {
        if !self.consumed.contains(&entry)
            && self.consumed.len() < MAX_LIFECYCLE_RENDER_EVIDENCE_ENTRIES
        {
            self.consumed.push(entry);
        }
    }

    pub fn contains(
        &self,
        presentation_identity: PresentationRetainedVisualIdentity,
        payload_id: PresentationRetainedVisualPayloadId,
        root_surface_id: u32,
    ) -> bool {
        self.consumed.iter().any(|entry| {
            entry.presentation_identity == presentation_identity
                && entry.payload_id == payload_id
                && entry.root_surface_id == root_surface_id
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleRenderFallbackReason {
    ResolvedSourceAllocation,
    ResolvedSourceCapture,
    MinimizedSnapshotUnavailable,
    LampProgramUnavailable,
    LifecycleResourceUnavailable,
    MeshBudget,
    NoConsumedRepresentation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LifecycleRenderFallbackEntry {
    pub window_id: WindowId,
    pub root_surface_id: u32,
    pub presentation_identity: PresentationRetainedVisualIdentity,
    pub payload_id: PresentationRetainedVisualPayloadId,
    pub effect: LifecycleEffectKind,
    pub reason: LifecycleRenderFallbackReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleRenderFallbacks {
    pub failed: Vec<LifecycleRenderFallbackEntry>,
}

impl LifecycleRenderFallbacks {
    pub fn record(&mut self, entry: LifecycleRenderFallbackEntry) {
        if !self.failed.iter().any(|existing| {
            existing.window_id == entry.window_id
                && existing.root_surface_id == entry.root_surface_id
                && existing.presentation_identity == entry.presentation_identity
                && existing.payload_id == entry.payload_id
        }) && self.failed.len() < MAX_LIFECYCLE_RENDER_FALLBACK_ENTRIES
        {
            self.failed.push(entry);
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.failed.is_empty()
    }
}

/// Returns the finite conservative region that can be affected by a Lamp
/// representation. All three lifecycle rectangles participate because the
/// warp can cover any of them over the transition.
pub fn lamp_footprint(visual_group: LifecycleVisualGroup) -> Option<PresentationRect> {
    if !valid_visual_group(visual_group) {
        return None;
    }
    let left = visual_group
        .presented_source_visual_rect
        .x()
        .min(visual_group.canonical_visual_rect.x())
        .min(visual_group.anchor_rect.x());
    let top = visual_group
        .presented_source_visual_rect
        .y()
        .min(visual_group.canonical_visual_rect.y())
        .min(visual_group.anchor_rect.y());
    let right = (visual_group.presented_source_visual_rect.x()
        + visual_group.presented_source_visual_rect.width())
    .max(visual_group.canonical_visual_rect.x() + visual_group.canonical_visual_rect.width())
    .max(visual_group.anchor_rect.x() + visual_group.anchor_rect.width());
    let bottom = (visual_group.presented_source_visual_rect.y()
        + visual_group.presented_source_visual_rect.height())
    .max(visual_group.canonical_visual_rect.y() + visual_group.canonical_visual_rect.height())
    .max(visual_group.anchor_rect.y() + visual_group.anchor_rect.height());
    let bump = visual_group.bump_distance.max(0.0);
    let (axis_start, axis_end) = axis_bounds(
        visual_group.presented_source_visual_rect,
        visual_group.lamp_direction,
    );
    let (left, top, right, bottom) = match visual_group.lamp_direction {
        LampDirection::Top | LampDirection::Bottom => (
            left,
            top.min(axis_start - bump),
            right,
            bottom.max(axis_end + bump),
        ),
        LampDirection::Left | LampDirection::Right => (
            left.min(axis_start - bump),
            top,
            right.max(axis_end + bump),
            bottom,
        ),
    };
    PresentationRect::new(left, top, right - left, bottom - top)
}

pub fn lamp_footprint_intersects_output(
    visual_group: LifecycleVisualGroup,
    output_width: u32,
    output_height: u32,
) -> bool {
    let Some(footprint) = lamp_footprint(visual_group) else {
        return false;
    };
    footprint.x() < f64::from(output_width)
        && footprint.y() < f64::from(output_height)
        && footprint.x() + footprint.width() > 0.0
        && footprint.y() + footprint.height() > 0.0
}

pub fn lifecycle_visual_transition_bounds(
    effect: LifecycleEffectKind,
    visual_group: LifecycleVisualGroup,
    progress: f64,
) -> Option<PresentationRect> {
    match effect {
        LifecycleEffectKind::Lamp => lamp_footprint(visual_group),
        LifecycleEffectKind::Squash => {
            let _current_visual = crate::window_lifecycle_squash::squash_visual_rect(
                visual_group.presented_source_client_rect,
                visual_group.anchor_rect,
                visual_group.presented_source_visual_rect,
                progress,
            )?;
            crate::window_lifecycle_squash::squash_visual_transition_bounds(
                visual_group.presented_source_client_rect,
                visual_group.anchor_rect,
                visual_group.presented_source_visual_rect,
            )
        }
    }
}

pub(crate) fn lifecycle_visual_bounds_intersect_output(
    effect: LifecycleEffectKind,
    visual_group: LifecycleVisualGroup,
    progress: f64,
    output_width: u32,
    output_height: u32,
) -> bool {
    lifecycle_visual_transition_bounds(effect, visual_group, progress).is_some_and(|bounds| {
        bounds.x() < f64::from(output_width)
            && bounds.y() < f64::from(output_height)
            && bounds.x() + bounds.width() > 0.0
            && bounds.y() + bounds.height() > 0.0
    })
}

pub fn visible_lifecycle_samples(
    samples: &[LifecycleFrameSample],
    output_scale: f64,
    output_width: u32,
    output_height: u32,
) -> impl Iterator<Item = LifecycleFrameSample> + '_ {
    let output_scale = if output_scale.is_finite() {
        output_scale.max(1.0)
    } else {
        1.0
    };
    samples.iter().copied().filter(move |sample| {
        lifecycle_visual_transition_bounds(sample.effect, sample.visual_group, sample.progress)
            .is_some_and(|bounds| {
                let x = bounds.x() * output_scale;
                let y = bounds.y() * output_scale;
                let width = bounds.width() * output_scale;
                let height = bounds.height() * output_scale;
                x < f64::from(output_width)
                    && y < f64::from(output_height)
                    && x + width > 0.0
                    && y + height > 0.0
            })
    })
}

pub(crate) fn lifecycle_sample_requires_physical_ack(
    effect: LifecycleEffectKind,
    visual_group: LifecycleVisualGroup,
    progress: f64,
    effect_opacity: f64,
    mathematically_settled: bool,
    output_width: u32,
    output_height: u32,
) -> bool {
    lifecycle_visual_bounds_intersect_output(
        effect,
        visual_group,
        progress,
        output_width,
        output_height,
    ) && match effect {
        // The Lamp stays opaque through p = 1 (the Dock reveals its tile at
        // landing), so opacity no longer marks the end: a settled Lamp has
        // nothing left to present and may retire without a physical ack.
        LifecycleEffectKind::Lamp => effect_opacity > f64::EPSILON && !mathematically_settled,
        LifecycleEffectKind::Squash => effect_opacity > f64::EPSILON || mathematically_settled,
    }
}

pub fn squash_client_rect_at_progress(
    source_client_rect: PresentationRect,
    anchor_rect: PresentationRect,
    progress: f64,
) -> Option<PresentationRect> {
    crate::window_lifecycle_squash::squash_client_rect(source_client_rect, anchor_rect, progress)
}

pub fn squash_transform_rect(
    source_client_rect: PresentationRect,
    current_client_rect: PresentationRect,
    source_rect: PresentationRect,
) -> Option<PresentationRect> {
    crate::window_lifecycle_squash::squash_transform_rect(
        source_client_rect,
        current_client_rect,
        source_rect,
    )
}

pub fn squash_visual_rect_at_progress(
    source_client_rect: PresentationRect,
    anchor_rect: PresentationRect,
    source_visual_rect: PresentationRect,
    progress: f64,
) -> Option<PresentationRect> {
    crate::window_lifecycle_squash::squash_visual_rect(
        source_client_rect,
        anchor_rect,
        source_visual_rect,
        progress,
    )
}

fn lifecycle_snapshot_signature(samples: &[LifecycleFrameSample]) -> u64 {
    let mut signature = 0xcbf2_9ce4_8422_2325_u64;
    for sample in samples {
        for value in [
            sample.window_id.get(),
            u64::from(sample.root_surface_id),
            sample.presentation_identity.scene_node_id().get(),
            match sample.presentation_identity.kind() {
                crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle => 1,
                crate::presentation_animation::PresentationRetainedVisualKind::WindowExit => 2,
            },
            sample.presentation_identity.transaction_id().get(),
            sample.presentation_identity.revision_id().get(),
            sample.payload_id.get(),
            sample.visual_group.canonical_client_rect.x().to_bits(),
            sample.visual_group.canonical_client_rect.y().to_bits(),
            sample.visual_group.canonical_client_rect.width().to_bits(),
            sample.visual_group.canonical_client_rect.height().to_bits(),
            sample.visual_group.canonical_visual_rect.x().to_bits(),
            sample.visual_group.canonical_visual_rect.y().to_bits(),
            sample.visual_group.canonical_visual_rect.width().to_bits(),
            sample.visual_group.canonical_visual_rect.height().to_bits(),
            sample
                .visual_group
                .presented_source_client_rect
                .x()
                .to_bits(),
            sample
                .visual_group
                .presented_source_client_rect
                .y()
                .to_bits(),
            sample
                .visual_group
                .presented_source_client_rect
                .width()
                .to_bits(),
            sample
                .visual_group
                .presented_source_client_rect
                .height()
                .to_bits(),
            sample
                .visual_group
                .presented_source_visual_rect
                .x()
                .to_bits(),
            sample
                .visual_group
                .presented_source_visual_rect
                .y()
                .to_bits(),
            sample
                .visual_group
                .presented_source_visual_rect
                .width()
                .to_bits(),
            sample
                .visual_group
                .presented_source_visual_rect
                .height()
                .to_bits(),
            sample.visual_group.anchor_rect.x().to_bits(),
            sample.visual_group.anchor_rect.y().to_bits(),
            sample.visual_group.anchor_rect.width().to_bits(),
            sample.visual_group.anchor_rect.height().to_bits(),
            sample.visual_group.portal_rect.x().to_bits(),
            sample.visual_group.portal_rect.y().to_bits(),
            sample.visual_group.portal_rect.width().to_bits(),
            sample.visual_group.portal_rect.height().to_bits(),
            sample.visual_group.sink_rect.x().to_bits(),
            sample.visual_group.sink_rect.y().to_bits(),
            sample.visual_group.sink_rect.width().to_bits(),
            sample.visual_group.sink_rect.height().to_bits(),
            sample.visual_group.shape_factor.to_bits(),
            sample.visual_group.bump_distance.to_bits(),
            sample.progress.to_bits(),
            sample.effect_opacity.to_bits(),
            u64::from(sample.mathematically_settled),
            match sample.direction {
                LifecycleDirection::Minimize => 1,
                LifecycleDirection::Restore => 2,
            },
            match sample.visual_group.lamp_direction {
                LampDirection::Top => 3,
                LampDirection::Right => 4,
                LampDirection::Bottom => 5,
                LampDirection::Left => 6,
            },
            match sample.effect {
                LifecycleEffectKind::Lamp => 7,
                LifecycleEffectKind::Squash => 8,
            },
        ] {
            signature ^= value;
            signature = signature.wrapping_mul(0x1000_0000_01b3);
        }
    }
    signature
}

#[derive(Debug, Clone, Copy)]
struct LifecycleMotionState {
    presentation_identity: PresentationRetainedVisualIdentity,
    direction: LifecycleDirection,
    effect: LifecycleEffectKind,
    canonical_opacity: f64,
    start_progress: f64,
    target_progress: f64,
    started_at: AnimationTime,
    duration_nanos: u64,
}

#[derive(Debug)]
pub struct WindowLifecycleAnimator {
    enabled: bool,
    transitions: BTreeMap<PresentationRetainedVisualIdentity, LifecycleMotionState>,
    #[cfg(test)]
    fail_next_start: bool,
}

impl Default for WindowLifecycleAnimator {
    fn default() -> Self {
        Self::new(true)
    }
}

impl WindowLifecycleAnimator {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            transitions: BTreeMap::new(),
            #[cfg(test)]
            fail_next_start: false,
        }
    }

    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(
        &mut self,
        enabled: bool,
        active_identities: &[PresentationRetainedVisualIdentity],
        now: AnimationTime,
    ) {
        if self.enabled && !enabled {
            for identity in active_identities {
                if let Some(transition) = self.transitions.get_mut(identity) {
                    let current = transition_progress(transition, now);
                    transition.start_progress = current;
                    transition.target_progress = transition.direction.target_progress();
                    transition.started_at = now;
                    transition.duration_nanos = 0;
                }
            }
        }
        self.enabled = enabled;
    }

    pub(crate) fn start_or_reverse(
        &mut self,
        request: LifecycleMotionRequest,
        previous_identity: Option<PresentationRetainedVisualIdentity>,
        now: AnimationTime,
        speed: f64,
    ) -> Option<PresentationRetainedVisualIdentity> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_start) {
            return None;
        }
        let LifecycleMotionRequest {
            presentation_identity,
            direction,
            effect: requested_effect,
            canonical_opacity: requested_canonical_opacity,
        } = request;
        if presentation_identity.kind()
            != crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle
            || self.transitions.contains_key(&presentation_identity)
        {
            return None;
        }
        let previous = if let Some(previous_identity) = previous_identity {
            if previous_identity.scene_node_id() != presentation_identity.scene_node_id()
                || previous_identity.kind() != presentation_identity.kind()
            {
                return None;
            }
            Some(*self.transitions.get(&previous_identity)?)
        } else {
            None
        };
        let effect = previous
            .map(|transition| transition.effect)
            .unwrap_or(requested_effect);
        let canonical_opacity = previous
            .map(|transition| transition.canonical_opacity)
            .unwrap_or(requested_canonical_opacity);
        let start_progress = previous
            .as_ref()
            .map(|transition| transition_progress(transition, now))
            .unwrap_or_else(|| match direction {
                LifecycleDirection::Minimize => 0.0,
                LifecycleDirection::Restore => 1.0,
            });
        let remaining = (direction.target_progress() - start_progress).abs();
        let duration_nanos = if !self.enabled {
            0
        } else {
            match effect {
                LifecycleEffectKind::Lamp => {
                    crate::window_lifecycle_squash::lifecycle_duration_nanos(
                        effect.base_duration_ms(),
                        speed,
                        remaining,
                    )
                }
                LifecycleEffectKind::Squash => {
                    crate::window_lifecycle_squash::squash_duration_nanos(speed, remaining)
                }
            }
        };
        let transition = LifecycleMotionState {
            presentation_identity,
            direction,
            effect,
            canonical_opacity,
            start_progress,
            target_progress: direction.target_progress(),
            started_at: now,
            duration_nanos,
        };
        if let Some(previous_identity) = previous_identity {
            self.transitions.remove(&previous_identity);
        }
        self.transitions.insert(presentation_identity, transition);
        Some(presentation_identity)
    }

    pub fn cancel(
        &mut self,
        presentation_identity: PresentationRetainedVisualIdentity,
    ) -> Option<PresentationRetainedVisualIdentity> {
        self.transitions
            .remove(&presentation_identity)
            .map(|transition| transition.presentation_identity)
    }

    /// Clear executor entries for an explicitly torn-down logical owner.
    /// This is cache cleanup only; it does not identify the active owner.
    pub(crate) fn cancel_scene_executions(
        &mut self,
        scene_node_id: crate::core::SceneNodeId,
    ) -> Vec<PresentationRetainedVisualIdentity> {
        let identities = self
            .transitions
            .keys()
            .filter(|identity| identity.scene_node_id() == scene_node_id)
            .copied()
            .collect::<Vec<_>>();
        for identity in &identities {
            self.transitions.remove(identity);
        }
        identities
    }

    pub fn cancel_all(&mut self) -> Vec<PresentationRetainedVisualIdentity> {
        let identities = self.transitions.keys().copied().collect();
        self.transitions.clear();
        identities
    }

    pub(crate) fn sample(
        &self,
        presentation_identity: PresentationRetainedVisualIdentity,
        now: AnimationTime,
    ) -> Option<LifecycleMotionSample> {
        self.transitions
            .get(&presentation_identity)
            .map(|transition| sample_transition(transition, now))
    }

    pub fn acknowledge(
        &mut self,
        presentation_identity: PresentationRetainedVisualIdentity,
        mathematically_settled: bool,
    ) -> Option<PresentationRetainedVisualIdentity> {
        if !mathematically_settled {
            return None;
        }
        self.transitions
            .remove(&presentation_identity)
            .map(|transition| transition.presentation_identity)
    }

    /// Snap one exact transition to its semantic endpoint while retaining
    /// lifecycle ownership until the endpoint is physically presented.
    pub fn snap_to_endpoint(
        &mut self,
        presentation_identity: PresentationRetainedVisualIdentity,
        now: AnimationTime,
    ) -> bool {
        let Some(transition) = self.transitions.get_mut(&presentation_identity) else {
            return false;
        };
        transition.start_progress = transition.direction.target_progress();
        transition.target_progress = transition.direction.target_progress();
        transition.started_at = now;
        transition.duration_nanos = 0;
        true
    }

    /// Retire one exact transition after the renderer has requested a
    /// recoverable lifecycle fallback. This is not a physical presentation
    /// acknowledgement and therefore does not affect any physical ledger.
    pub fn retire_render_fallback(
        &mut self,
        presentation_identity: PresentationRetainedVisualIdentity,
    ) -> Option<PresentationRetainedVisualIdentity> {
        self.transitions
            .remove(&presentation_identity)
            .map(|transition| transition.presentation_identity)
    }

    /// Retire a transition proven unable to change this output. This is a
    /// logical no-visual-change settlement, not physical presentation ACK.
    pub fn settle_no_visual_change(
        &mut self,
        presentation_identity: PresentationRetainedVisualIdentity,
    ) -> Option<PresentationRetainedVisualIdentity> {
        self.transitions
            .remove(&presentation_identity)
            .map(|transition| transition.presentation_identity)
    }

    pub fn active_count(&self) -> usize {
        self.transitions.len()
    }

    #[cfg(test)]
    pub(crate) fn fail_next_start_for_test(&mut self) {
        self.fail_next_start = true;
    }
}

fn sample_transition(
    transition: &LifecycleMotionState,
    now: AnimationTime,
) -> LifecycleMotionSample {
    let progress = transition_progress(transition, now);
    LifecycleMotionSample {
        presentation_identity: transition.presentation_identity,
        progress,
        effect_opacity: match transition.effect {
            LifecycleEffectKind::Lamp => lamp_opacity(progress),
            LifecycleEffectKind::Squash => crate::window_lifecycle_squash::squash_opacity(
                progress,
                transition.canonical_opacity,
            ),
        },
        effect: transition.effect,
        direction: transition.direction,
        mathematically_settled: (progress - transition.target_progress).abs() <= f64::EPSILON,
    }
}

fn transition_progress(transition: &LifecycleMotionState, now: AnimationTime) -> f64 {
    if transition.duration_nanos == 0 {
        return transition.target_progress;
    }
    let elapsed = now
        .as_nanos()
        .saturating_sub(transition.started_at.as_nanos());
    let timeline = (elapsed as f64 / transition.duration_nanos as f64).clamp(0.0, 1.0);
    (transition.start_progress
        + (transition.target_progress - transition.start_progress) * timeline)
        .clamp(0.0, 1.0)
}

pub fn canonical_visual_rect(
    canonical_client_rect: PresentationRect,
    owned_visual_rects: impl IntoIterator<Item = PresentationRect>,
    decoration_rect: Option<PresentationRect>,
) -> Option<PresentationRect> {
    if !valid_rect(canonical_client_rect) {
        return None;
    }
    let mut left = canonical_client_rect.x();
    let mut top = canonical_client_rect.y();
    let mut right = left + canonical_client_rect.width();
    let mut bottom = top + canonical_client_rect.height();
    for rect in owned_visual_rects {
        if !valid_rect(rect) {
            return None;
        }
        left = left.min(rect.x());
        top = top.min(rect.y());
        right = right.max(rect.x() + rect.width());
        bottom = bottom.max(rect.y() + rect.height());
    }
    if let Some(rect) = decoration_rect {
        if !valid_rect(rect) {
            return None;
        }
        left = left.min(rect.x());
        top = top.min(rect.y());
        right = right.max(rect.x() + rect.width());
        bottom = bottom.max(rect.y() + rect.height());
    }
    PresentationRect::new(left, top, right - left, bottom - top)
}

pub fn presented_visual_rect(
    canonical_client_rect: PresentationRect,
    canonical_visual_rect: PresentationRect,
    presented_source_client_rect: PresentationRect,
) -> Option<PresentationRect> {
    if !valid_lamp_rects(
        canonical_client_rect,
        canonical_visual_rect,
        presented_source_client_rect,
    ) {
        return None;
    }
    let scale_x = presented_source_client_rect.width() / canonical_client_rect.width();
    let scale_y = presented_source_client_rect.height() / canonical_client_rect.height();
    PresentationRect::new(
        presented_source_client_rect.x()
            + (canonical_visual_rect.x() - canonical_client_rect.x()) * scale_x,
        presented_source_client_rect.y()
            + (canonical_visual_rect.y() - canonical_client_rect.y()) * scale_y,
        canonical_visual_rect.width() * scale_x,
        canonical_visual_rect.height() * scale_y,
    )
}

/// Fit the complete visual group inside the Dock anchor while preserving its
/// aspect ratio. The portal is centered on both axes, matching the Dock's
/// aspect-fitted, centered minimized-window tile, so the genie lands exactly
/// on the tile for every direction.
pub fn lamp_portal_rect(
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    _direction: LampDirection,
) -> Option<PresentationRect> {
    if !valid_rect(source_rect) || !valid_rect(anchor_rect) {
        return None;
    }
    let scale = (anchor_rect.width() / source_rect.width())
        .min(anchor_rect.height() / source_rect.height());
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let width = source_rect.width() * scale;
    let height = source_rect.height() * scale;
    let x = anchor_rect.x() + (anchor_rect.width() - width) * 0.5;
    let y = anchor_rect.y() + (anchor_rect.height() - height) * 0.5;
    let portal = PresentationRect::new(x, y, width, height)?;
    (valid_rect(portal) && rect_contains_rect(anchor_rect, portal)).then_some(portal)
}

/// Place a thin terminal sink at a fixed depth inside the Dock anchor.
///
/// The portal supplies the aspect-preserved aperture on the cross axis. The
/// sink's main-axis center is measured from the edge facing the Dock, so its
/// depth is independent of the source aspect ratio. All directions use the
/// same axis construction with only the near-edge sign rotated.
pub fn lamp_sink_rect(
    anchor_rect: PresentationRect,
    portal_rect: PresentationRect,
    direction: LampDirection,
    sink_thickness: f64,
) -> Option<PresentationRect> {
    if !valid_rect(anchor_rect)
        || !valid_rect(portal_rect)
        || !rect_contains_rect(anchor_rect, portal_rect)
        || !sink_thickness.is_finite()
    {
        return None;
    }
    let (portal_start, portal_end) = axis_bounds(portal_rect, direction);
    let axis_extent = portal_end - portal_start;
    if !portal_start.is_finite() || !portal_end.is_finite() || !axis_extent.is_finite() {
        return None;
    }
    let thickness = sink_thickness.max(f64::MIN_POSITIVE).min(axis_extent);
    let axis_start = match direction {
        LampDirection::Bottom | LampDirection::Right => portal_start,
        LampDirection::Top | LampDirection::Left => portal_end - thickness,
    };
    let sink = match direction {
        LampDirection::Top | LampDirection::Bottom => {
            PresentationRect::new(portal_rect.x(), axis_start, portal_rect.width(), thickness)?
        }
        LampDirection::Left | LampDirection::Right => {
            PresentationRect::new(axis_start, portal_rect.y(), thickness, portal_rect.height())?
        }
    };
    (valid_rect(sink)
        && rect_contains_rect(anchor_rect, sink)
        && rect_contains_rect(portal_rect, sink))
    .then_some(sink)
}

fn rect_contains_rect(outer: PresentationRect, inner: PresentationRect) -> bool {
    inner.x() >= outer.x()
        && inner.y() >= outer.y()
        && inner.x() + inner.width() <= outer.x() + outer.width()
        && inner.y() + inner.height() <= outer.y() + outer.height()
}

fn valid_rect(rect: PresentationRect) -> bool {
    rect.x().is_finite()
        && rect.y().is_finite()
        && rect.width().is_finite()
        && rect.height().is_finite()
        && rect.width() > 0.0
        && rect.height() > 0.0
}

fn valid_visual_group(group: LifecycleVisualGroup) -> bool {
    valid_rect(group.canonical_client_rect)
        && valid_rect(group.canonical_visual_rect)
        && valid_rect(group.presented_source_client_rect)
        && valid_rect(group.presented_source_visual_rect)
        && valid_rect(group.anchor_rect)
        && valid_rect(group.portal_rect)
        && valid_rect(group.sink_rect)
        && rect_contains_rect(group.anchor_rect, group.portal_rect)
        && rect_contains_rect(group.anchor_rect, group.sink_rect)
        && group.shape_factor.is_finite()
        && group.shape_factor >= 0.0
        && group.bump_distance.is_finite()
        && group.bump_distance >= 0.0
}

pub(crate) fn valid_lifecycle_visual_group(group: LifecycleVisualGroup) -> bool {
    valid_visual_group(group)
}

fn infer_lamp_direction(
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    output_width: u32,
    output_height: u32,
) -> LampDirection {
    let output_width = f64::from(output_width.max(1));
    let output_height = f64::from(output_height.max(1));
    let distances = [
        (anchor_rect.y().abs(), LampDirection::Top),
        (
            (output_height - anchor_rect.y() - anchor_rect.height()).abs(),
            LampDirection::Bottom,
        ),
        (anchor_rect.x().abs(), LampDirection::Left),
        (
            (output_width - anchor_rect.x() - anchor_rect.width()).abs(),
            LampDirection::Right,
        ),
    ];
    let minimum = distances
        .iter()
        .map(|(distance, _)| *distance)
        .fold(f64::INFINITY, f64::min);
    let ties = distances
        .iter()
        .filter(|(distance, _)| (*distance - minimum).abs() <= 1.0)
        .count();
    if ties == 1 && minimum <= output_width.min(output_height) * 0.25 {
        distances
            .iter()
            .find(|(distance, _)| (*distance - minimum).abs() <= 1.0)
            .map(|(_, direction)| *direction)
            .unwrap_or_else(|| fallback_lamp_direction(source_rect, anchor_rect))
    } else {
        fallback_lamp_direction(source_rect, anchor_rect)
    }
}

fn fallback_lamp_direction(
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
) -> LampDirection {
    let source_center_x = source_rect.x() + source_rect.width() * 0.5;
    let source_center_y = source_rect.y() + source_rect.height() * 0.5;
    let anchor_center_x = anchor_rect.x() + anchor_rect.width() * 0.5;
    let anchor_center_y = anchor_rect.y() + anchor_rect.height() * 0.5;
    let delta_x = anchor_center_x - source_center_x;
    let delta_y = anchor_center_y - source_center_y;
    if delta_y.abs() >= delta_x.abs() {
        if delta_y >= 0.0 {
            LampDirection::Bottom
        } else {
            LampDirection::Top
        }
    } else if delta_x >= 0.0 {
        LampDirection::Right
    } else {
        LampDirection::Left
    }
}

fn axis_bounds(rect: PresentationRect, direction: LampDirection) -> (f64, f64) {
    match direction {
        LampDirection::Top | LampDirection::Bottom => (rect.y(), rect.y() + rect.height()),
        LampDirection::Left | LampDirection::Right => (rect.x(), rect.x() + rect.width()),
    }
}

fn lamp_shape_factor(
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    direction: LampDirection,
) -> f64 {
    let extent = match direction {
        LampDirection::Top | LampDirection::Bottom => source_rect.height(),
        LampDirection::Left | LampDirection::Right => source_rect.width(),
    }
    .max(1.0);
    let (source_start, source_end) = axis_bounds(source_rect, direction);
    let (anchor_start, anchor_end) = axis_bounds(anchor_rect, direction);
    let gap = if source_end < anchor_start {
        anchor_start - source_end
    } else if anchor_end < source_start {
        source_start - anchor_end
    } else {
        0.0
    };
    let closeness = 1.0 / (1.0 + gap / extent);
    (ASTREA_LAMP_INITIAL_SHAPE_FACTOR
        + (ASTREA_LAMP_MAX_SHAPE_FACTOR - ASTREA_LAMP_INITIAL_SHAPE_FACTOR) * closeness)
        .clamp(
            ASTREA_LAMP_INITIAL_SHAPE_FACTOR,
            ASTREA_LAMP_MAX_SHAPE_FACTOR,
        )
}

fn lamp_bump_distance(
    source_rect: PresentationRect,
    anchor_rect: PresentationRect,
    direction: LampDirection,
) -> f64 {
    let (source_start, source_end) = axis_bounds(source_rect, direction);
    let (anchor_start, anchor_end) = axis_bounds(anchor_rect, direction);
    (source_end.min(anchor_end) - source_start.max(anchor_start)).max(0.0)
}

fn valid_lamp_rects(
    source: PresentationRect,
    full_window: PresentationRect,
    anchor: PresentationRect,
) -> bool {
    [source, full_window, anchor].iter().all(|rect| {
        rect.x().is_finite()
            && rect.y().is_finite()
            && rect.width().is_finite()
            && rect.height().is_finite()
            && rect.width() > 0.0
            && rect.height() > 0.0
    })
}

/// The single global Lamp temporal curve; all other channels derive from it.
fn in_out_cubic(value: f64) -> f64 {
    let value = value.clamp(0.0, 1.0);
    if value < 0.5 {
        4.0 * value * value * value
    } else {
        1.0 - (-2.0 * value + 2.0).powi(3) * 0.5
    }
}

fn smoothstep01(value: f64) -> f64 {
    let value = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    value * value * (3.0 - 2.0 * value)
}

/// Smooth in-out quadratic used for the slide phase: no flat dead zone, peak
/// speed is only twice the mean speed.
fn in_out_quad(value: f64) -> f64 {
    let value = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if value < 0.5 {
        2.0 * value * value
    } else {
        1.0 - (-2.0 * value + 2.0).powi(2) * 0.5
    }
}

fn windowed(progress: f64, start: f64, end: f64) -> f64 {
    ((progress - start) / (end - start)).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LampMotionChannels {
    pub temporal_progress: f64,
    /// Curve phase: how far the side edges have bent toward the portal.
    pub contraction_progress: f64,
    /// Slide phase of the far edge toward the portal's far edge.
    pub translation_progress: f64,
    /// Slide phase of the near edge toward the portal's near edge.
    pub near_translation_progress: f64,
    /// Share of the window (from the far edge) still outside its final place.
    /// Starts at 1 and falls to 0 once the near edge has landed: rows past the
    /// fill line sit at their final position in the portal, so the tile builds
    /// up from the near edge and the far edge lands last.
    pub fill_progress: f64,
    pub retreat_progress: f64,
}

pub fn lamp_motion_channels(progress: f64, bump_distance: f64) -> LampMotionChannels {
    let progress = normalized_progress(progress);
    LampMotionChannels {
        temporal_progress: progress,
        contraction_progress: in_out_cubic(progress / ASTREA_LAMP_CONTRACTION_END),
        translation_progress: in_out_quad(windowed(
            progress,
            ASTREA_LAMP_TRANSLATION_START,
            ASTREA_LAMP_TRANSLATION_END,
        )),
        near_translation_progress: in_out_quad(windowed(
            progress,
            ASTREA_LAMP_NEAR_TRANSLATION_START,
            ASTREA_LAMP_NEAR_TRANSLATION_END,
        )),
        fill_progress: 1.0
            - in_out_quad(windowed(
                progress,
                ASTREA_LAMP_NEAR_TRANSLATION_END,
                ASTREA_LAMP_TRANSLATION_END,
            )),
        retreat_progress: if bump_distance.is_finite() && bump_distance > f64::EPSILON {
            smoothstep01(progress / ASTREA_LAMP_RETREAT_END)
        } else {
            0.0
        },
    }
}

/// Funnel S-curve along the movement axis: zero tangent at both ends (cubic
/// Bezier with control ordinates 0 and 1), `0` at the source far edge, `1` at
/// the slot's near edge and beyond.
pub fn cubic_funnel_profile(t: f64) -> f64 {
    smoothstep01(t)
}

fn retreat_source_axis(source_axis: f64, direction: LampDirection, retreat_distance: f64) -> f64 {
    match direction {
        LampDirection::Top | LampDirection::Left => source_axis + retreat_distance,
        LampDirection::Bottom | LampDirection::Right => source_axis - retreat_distance,
    }
}

fn axis_position(rect: PresentationRect, direction: LampDirection, normalized: f64) -> f64 {
    let normalized = normalized.clamp(0.0, 1.0);
    match direction {
        LampDirection::Top => rect.y() + rect.height() * (1.0 - normalized),
        LampDirection::Bottom => rect.y() + rect.height() * normalized,
        LampDirection::Left => rect.x() + rect.width() * (1.0 - normalized),
        LampDirection::Right => rect.x() + rect.width() * normalized,
    }
}

fn cross_position(rect: PresentationRect, direction: LampDirection, normalized: f64) -> f64 {
    let normalized = normalized.clamp(0.0, 1.0);
    match direction {
        LampDirection::Top | LampDirection::Bottom => rect.x() + rect.width() * normalized,
        LampDirection::Left | LampDirection::Right => rect.y() + rect.height() * normalized,
    }
}

fn movement_extent(rect: PresentationRect, direction: LampDirection) -> f64 {
    match direction {
        LampDirection::Top | LampDirection::Bottom => rect.height(),
        LampDirection::Left | LampDirection::Right => rect.width(),
    }
    .max(1.0)
}

pub fn lamp_warp_point_directional(
    source: PresentationRect,
    anchor: PresentationRect,
    direction: LampDirection,
    shape_factor: f64,
    bump_distance: f64,
    channels: LampMotionChannels,
    point: [f64; 2],
) -> [f64; 2] {
    let Some(portal) = lamp_portal_rect(source, anchor, direction) else {
        return [0.0, 0.0];
    };
    lamp_warp_point_directional_to_target(
        source,
        portal,
        direction,
        shape_factor,
        bump_distance,
        channels,
        point,
    )
}

fn lamp_warp_point_directional_to_target(
    source: PresentationRect,
    target: PresentationRect,
    direction: LampDirection,
    _shape_factor: f64,
    bump_distance: f64,
    channels: LampMotionChannels,
    point: [f64; 2],
) -> [f64; 2] {
    if !valid_rect(source) || !valid_rect(target) || !point.into_iter().all(f64::is_finite) {
        return [0.0, 0.0];
    }
    let u = ((point[0] - source.x()) / source.width()).clamp(0.0, 1.0);
    let v = ((point[1] - source.y()) / source.height()).clamp(0.0, 1.0);
    let movement_normalized = match direction {
        LampDirection::Top => 1.0 - v,
        LampDirection::Right => u,
        LampDirection::Bottom => v,
        LampDirection::Left => 1.0 - u,
    };
    let cross_normalized = match direction {
        LampDirection::Top | LampDirection::Bottom => u,
        LampDirection::Left | LampDirection::Right => v,
    };
    let retreat_distance = if bump_distance.is_finite() {
        bump_distance
            .max(0.0)
            .min(movement_extent(source, direction))
            * channels.retreat_progress.clamp(0.0, 1.0)
    } else {
        0.0
    };
    // Far and near edges travel independently; rows are spread linearly
    // between them.
    let far_source = retreat_source_axis(
        axis_position(source, direction, 0.0),
        direction,
        retreat_distance,
    );
    let near_source = retreat_source_axis(
        axis_position(source, direction, 1.0),
        direction,
        retreat_distance,
    );
    let far_target = axis_position(target, direction, 0.0);
    let near_target = axis_position(target, direction, 1.0);
    let far =
        far_source + (far_target - far_source) * channels.translation_progress.clamp(0.0, 1.0);
    let near = near_source
        + (near_target - near_source) * channels.near_translation_progress.clamp(0.0, 1.0);
    // Rows past the fill line have landed in their final portal position; the
    // rest are spread between the far edge and the fill line. The fill window
    // starts once the near edge has landed, so both branches meet there.
    let fill = channels.fill_progress.clamp(0.0, 1.0);
    let axis = if fill >= 1.0 {
        far + (near - far) * movement_normalized
    } else if movement_normalized >= fill {
        axis_position(target, direction, movement_normalized)
    } else {
        let lower = axis_position(target, direction, fill);
        far + (lower - far) * (movement_normalized / fill)
    };

    // The funnel lives in screen space below the window, as on macOS: rows
    // keep their full width (and stay readable) until they cross the window's
    // original near edge, then narrow along the S-curve down to the slot.
    // A window close to the Dock still gets a funnel of a usable length.
    let sign = match direction {
        LampDirection::Bottom | LampDirection::Right => 1.0,
        LampDirection::Top | LampDirection::Left => -1.0,
    };
    let min_span = ASTREA_LAMP_MIN_FUNNEL_SPAN * movement_extent(source, direction);
    let funnel_start = if sign * (far_target - near_source) < min_span {
        far_target - sign * min_span
    } else {
        near_source
    };
    let span = sign * (far_target - funnel_start);
    let funnel = if span > 1.0 {
        cubic_funnel_profile(sign * (axis - funnel_start) / span)
    } else {
        1.0
    };
    let cross_completion = (channels.contraction_progress.clamp(0.0, 1.0) * funnel).clamp(0.0, 1.0);
    let source_cross = cross_position(source, direction, cross_normalized);
    let target_cross = cross_position(target, direction, cross_normalized);
    let cross = source_cross + (target_cross - source_cross) * cross_completion;

    let warped = match direction {
        LampDirection::Top | LampDirection::Bottom => [cross, axis],
        LampDirection::Left | LampDirection::Right => [axis, cross],
    };
    if warped.into_iter().all(f64::is_finite) {
        warped
    } else {
        [0.0, 0.0]
    }
}

pub fn lamp_warp_point(
    source: PresentationRect,
    anchor: PresentationRect,
    point: [f64; 2],
    progress: f64,
) -> [f64; 2] {
    let progress = normalized_progress(progress);
    if progress <= 0.0 {
        return point;
    }
    let direction = infer_lamp_direction(source, anchor, 1920, 1080);
    let Some(portal) = lamp_portal_rect(source, anchor, direction) else {
        return [0.0, 0.0];
    };
    if progress >= 1.0 {
        let u = ((point[0] - source.x()) / source.width()).clamp(0.0, 1.0);
        let v = ((point[1] - source.y()) / source.height()).clamp(0.0, 1.0);
        return [
            portal.x() + u * portal.width(),
            portal.y() + v * portal.height(),
        ];
    }
    let shape_factor = lamp_shape_factor(source, anchor, direction);
    let bump_distance = lamp_bump_distance(source, anchor, direction);
    lamp_warp_point_directional_to_target(
        source,
        portal,
        direction,
        shape_factor,
        bump_distance,
        lamp_motion_channels(progress, bump_distance),
        point,
    )
}

pub fn lamp_opacity(progress: f64) -> f64 {
    // The Dock shows its tile, at full size and at the portal, underneath the
    // genie before it lands; the genie then dissolves over that same image in
    // the last tenth so the hand-off is a crossfade instead of a cut.
    let progress = normalized_progress(progress);
    if progress <= ASTREA_LAMP_FINAL_OPACITY_START {
        return 1.0;
    }
    let tail = 1.0 - ASTREA_LAMP_FINAL_OPACITY_START;
    if tail <= f64::EPSILON {
        return 1.0;
    }
    let normalized = (progress - ASTREA_LAMP_FINAL_OPACITY_START) / tail;
    (1.0 - normalized * normalized * (3.0 - 2.0 * normalized)).clamp(0.0, 1.0)
}

pub fn lamp_warp_visual_point(
    visual_group: LifecycleVisualGroup,
    point: [f64; 2],
    progress: f64,
) -> [f64; 2] {
    let progress = normalized_progress(progress);
    if !valid_visual_group(visual_group) || !point.into_iter().all(f64::is_finite) {
        return [0.0, 0.0];
    }
    let source = visual_group.presented_source_visual_rect;
    if progress <= 0.0 {
        return point;
    }
    if progress >= 1.0 {
        let u = ((point[0] - source.x()) / source.width()).clamp(0.0, 1.0);
        let v = ((point[1] - source.y()) / source.height()).clamp(0.0, 1.0);
        return [
            visual_group.portal_rect.x() + u * visual_group.portal_rect.width(),
            visual_group.portal_rect.y() + v * visual_group.portal_rect.height(),
        ];
    }
    lamp_warp_point_directional_to_target(
        source,
        visual_group.portal_rect,
        visual_group.lamp_direction,
        visual_group.shape_factor,
        visual_group.bump_distance,
        lamp_motion_channels(progress, visual_group.bump_distance),
        point,
    )
}

fn normalized_progress(progress: f64) -> f64 {
    if progress.is_finite() {
        progress.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

pub fn lamp_warp_window_point(
    full_window: PresentationRect,
    source: PresentationRect,
    anchor: PresentationRect,
    point: [f64; 2],
    progress: f64,
) -> [f64; 2] {
    if !valid_lamp_rects(full_window, source, anchor) || !point.into_iter().all(f64::is_finite) {
        return [0.0, 0.0];
    }
    let u = ((point[0] - full_window.x()) / full_window.width()).clamp(0.0, 1.0);
    let v = ((point[1] - full_window.y()) / full_window.height()).clamp(0.0, 1.0);
    let source_point = [
        source.x() + u * source.width(),
        source.y() + v * source.height(),
    ];
    lamp_warp_point(source, anchor, source_point, progress)
}

#[cfg(test)]
#[path = "window_lifecycle_animation_tests.rs"]
mod tests;
