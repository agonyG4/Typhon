use super::effects::{EffectAnchor, EffectAnchorScope};
use super::state_data::ViewportSourceRect;
use super::{BufferIdentity, BufferSize, DmabufBufferHandle, SurfaceCommitSequence};
use crate::core::SceneNodeId;
use crate::effects::{EffectInstanceId, EffectProgramId, EffectRegion};
use wayland_server::protocol::wl_output;

pub(crate) const MAX_DIRECT_SCANOUT_EFFECT_DETAILS: usize = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectScanoutEffectDisposition {
    PresentationCulled,
    OutsideOutput,
    OccludedByOpaqueScanoutSource,
    ContributingAboveSource,
    ContributingAtSource,
    OutputPostProcess,
    UnknownOrder,
}

impl DirectScanoutEffectDisposition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PresentationCulled => "presentation_culled",
            Self::OutsideOutput => "outside_output",
            Self::OccludedByOpaqueScanoutSource => "occluded_by_scanout_source",
            Self::ContributingAboveSource => "contributing_above_source",
            Self::ContributingAtSource => "contributing_at_source",
            Self::OutputPostProcess => "output_post_process",
            Self::UnknownOrder => "unknown_order",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectScanoutEffectInstanceAnalysis {
    pub id: EffectInstanceId,
    pub program: EffectProgramId,
    pub anchor: EffectAnchor,
    pub region: EffectRegion,
    pub disposition: DirectScanoutEffectDisposition,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectScanoutEffectAnalysis {
    pub raw_instance_count: u32,
    pub presentation_instance_count: u32,
    pub culled_instance_count: u32,
    pub outside_output_instance_count: u32,
    pub occluded_instance_count: u32,
    pub contributing_instance_count: u32,
    pub requires_composition: bool,
    pub instances: Vec<DirectScanoutEffectInstanceAnalysis>,
    pub instances_truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirectScanoutEffectDoctorDetails {
    pub raw_instance_count: u32,
    pub presentation_instance_count: u32,
    pub culled_instance_count: u32,
    pub outside_output_instance_count: u32,
    pub occluded_instance_count: u32,
    pub contributing_instance_count: u32,
    pub requires_composition: bool,
    pub details: Vec<String>,
    pub details_truncated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectScanoutEffectSource {
    pub(crate) group_order: Option<u32>,
    pub(crate) surface_order: Option<u32>,
    pub(crate) can_occlude: bool,
}

#[derive(Debug, Clone)]
pub struct DirectScanoutSceneCandidate {
    pub surface_id: u32,
    pub root_surface_id: u32,
    pub surface_scene_node_id: SceneNodeId,
    pub window_scene_node_id: SceneNodeId,
    pub presented_window_rect: crate::compositor::PresentationRect,
    pub render_generation: u64,
    pub effect_identity_signature: u64,
    pub content_epoch: u64,
    pub generation: u64,
    pub surface_presentation_generation: u64,
    pub commit_sequence: SurfaceCommitSequence,
    pub buffer_identity: BufferIdentity,
    pub buffer: DmabufBufferHandle,
    pub buffer_size: BufferSize,
    pub output_size: BufferSize,
    pub viewport_identity_metadata_present: bool,
    pub primary_geometry: Option<crate::native::kms::AtomicPlaneGeometry>,
    pub presentation: crate::compositor::SurfacePresentationMetadata,
}

/// A short-lived, exact reservation for metadata-only preparation of one
/// unpublished attachment. It confers no right to sample or present pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingDirectReservation {
    pub(crate) tree_id: u64,
    pub(crate) commit_id: u64,
    pub(crate) acquire_id: u64,
    pub(crate) surface_id: u32,
    pub(crate) surface_generation: u64,
    pub(crate) sequence: SurfaceCommitSequence,
    pub(crate) buffer_id: crate::render_backend::buffer::BufferId,
    pub(crate) expires_at: std::time::Instant,
}

impl PendingDirectReservation {
    pub fn owner(&self) -> (u32, u64) {
        (self.surface_id, self.surface_generation)
    }

    pub fn remaining(&self, now: std::time::Instant) -> std::time::Duration {
        self.expires_at.saturating_duration_since(now)
    }

    /// An exact reservation can survive temporary scheduler contention.
    /// This is metadata validity only, independent of permission to import.
    pub fn is_current(
        &self,
        now: std::time::Instant,
        pending: Option<Self>,
        published: Option<&DirectScanoutSceneCandidate>,
    ) -> bool {
        !self.expired(now)
            && (pending.as_ref() == Some(self)
                || published.is_some_and(|candidate| self.matches_published(candidate)))
    }

    pub fn matches_published(&self, candidate: &DirectScanoutSceneCandidate) -> bool {
        candidate.surface_id == self.surface_id
            && candidate.root_surface_id == self.surface_id
            && candidate.surface_presentation_generation == self.surface_generation
            && candidate.commit_sequence == self.sequence
            && candidate.buffer_identity.id() == self.buffer_id
    }

    pub fn expired(&self, now: std::time::Instant) -> bool {
        now >= self.expires_at
    }
}

/// Borrowed allocation metadata. Only import/register it; never read it,
/// enqueue a KMS commit, or claim a release/callback from this descriptor.
pub struct PendingDirectPreparation<'a> {
    pub reservation: PendingDirectReservation,
    pub identity: &'a BufferIdentity,
    pub buffer: &'a DmabufBufferHandle,
}

/// A scene that passes every direct-scanout scene check except for the
/// source-buffer/output-mode size mismatch. This is diagnostic metadata only;
/// it must never be used to plan presentation.
#[derive(Debug, Clone)]
pub struct DirectScanoutProbeCandidate {
    pub buffer_identity: BufferIdentity,
    pub buffer: DmabufBufferHandle,
    pub buffer_size: BufferSize,
    pub output_size: BufferSize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectScanoutViewportCompatibility {
    pub(crate) identity: bool,
    pub(crate) metadata_present: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectScanoutSceneRejection {
    OwnerMissing,
    OwnerMinimized,
    OwnerDoesNotCoverOutput,
    OwnerRootBufferMissing,
    OwnerTreeHasAdditionalSurface,
    OwnerTreeContentAboveSource,
    NoOutputCoveringApplication,
    EffectRequiresComposition,
    OverlayVisible,
    FullscreenUnderlayVisible,
    ApplicationContentAbove,
    ServerSideDecorationVisible,
    PopupVisible,
    NonDmabuf,
    FormatNotProvenOpaque,
    ColorRequiresComposition,
    BufferSizeMismatch,
    BufferScaleUnsupported,
    BufferTransformUnsupported,
    ViewportSourceNonIdentity,
    ViewportDestinationNonIdentity,
    VisualClipPresent,
    PresentationClip,
    PlacementMismatch,
    ResizePreviewActive,
    AnimationTransform,
    PresentationOpacity,
    LifecycleAnimation,
    WindowExitAnimation,
    WorkspacePresentationTransition,
    WorkspaceOverview,
    SpecialWorkspacePresentationTransition,
    SpecialWorkspaceDim,
    PendingOrUnpublishedWork,
}

impl DirectScanoutSceneRejection {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OwnerMissing => "owner_missing",
            Self::OwnerMinimized => "owner_minimized",
            Self::OwnerDoesNotCoverOutput => "owner_does_not_cover_output",
            Self::OwnerRootBufferMissing => "owner_root_buffer_missing",
            Self::OwnerTreeHasAdditionalSurface => "owner_tree_has_additional_surface",
            Self::OwnerTreeContentAboveSource => "owner_tree_content_above_source",
            Self::NoOutputCoveringApplication => "no_output_covering_application",
            Self::EffectRequiresComposition => "effect_requires_composition",
            Self::OverlayVisible => "overlay_visible",
            Self::FullscreenUnderlayVisible => "fullscreen_underlay_visible",
            Self::ApplicationContentAbove => "application_content_above",
            Self::ServerSideDecorationVisible => "server_side_decoration_visible",
            Self::PopupVisible => "popup_visible",
            Self::NonDmabuf => "non_dmabuf",
            Self::FormatNotProvenOpaque => "format_not_proven_opaque",
            Self::ColorRequiresComposition => "color_requires_composition",
            Self::BufferSizeMismatch => "buffer_size_mismatch",
            Self::BufferScaleUnsupported => "buffer_scale_unsupported",
            Self::BufferTransformUnsupported => "buffer_transform_unsupported",
            Self::ViewportSourceNonIdentity => "viewport_source_non_identity",
            Self::ViewportDestinationNonIdentity => "viewport_destination_non_identity",
            Self::VisualClipPresent => "visual_clip_present",
            Self::PresentationClip => "presentation_clip",
            Self::PlacementMismatch => "placement_mismatch",
            Self::ResizePreviewActive => "resize_preview_active",
            Self::AnimationTransform => "animation_transform",
            Self::PresentationOpacity => "presentation_opacity",
            Self::LifecycleAnimation => "lifecycle_animation",
            Self::WindowExitAnimation => "window_exit_animation",
            Self::WorkspacePresentationTransition => "workspace_presentation_transition",
            Self::WorkspaceOverview => "workspace_overview",
            Self::SpecialWorkspacePresentationTransition => {
                "special_workspace_presentation_transition"
            }
            Self::SpecialWorkspaceDim => "special_workspace_dim",
            Self::PendingOrUnpublishedWork => "pending_or_unpublished_work",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectScanoutSceneBlockers {
    reasons: Vec<DirectScanoutSceneRejection>,
}

impl DirectScanoutSceneBlockers {
    pub const fn is_empty(&self) -> bool {
        self.reasons.is_empty()
    }

    pub fn reasons(&self) -> &[DirectScanoutSceneRejection] {
        &self.reasons
    }

    pub fn primary(&self) -> Option<DirectScanoutSceneRejection> {
        self.reasons.first().copied()
    }

    pub(crate) fn push(&mut self, reason: DirectScanoutSceneRejection) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }
}

#[cfg(test)]
pub(crate) fn classify_direct_scanout_effect(
    instance: &crate::compositor::ResolvedEffectInstance,
    source: DirectScanoutEffectSource,
    anchor_surface_order: Option<u32>,
) -> DirectScanoutEffectDisposition {
    classify_direct_scanout_effect_with_scene_orders(
        instance,
        source,
        instance.visual_group.map(|group| group.get()),
        anchor_surface_order,
    )
}

pub(crate) fn classify_direct_scanout_effect_with_scene_orders(
    instance: &crate::compositor::ResolvedEffectInstance,
    source: DirectScanoutEffectSource,
    effect_group_order: Option<u32>,
    anchor_surface_order: Option<u32>,
) -> DirectScanoutEffectDisposition {
    if instance.anchor == EffectAnchor::OutputPostProcess {
        return DirectScanoutEffectDisposition::OutputPostProcess;
    }
    let Some(effect_group_order) = effect_group_order else {
        return DirectScanoutEffectDisposition::UnknownOrder;
    };
    let Some(source_group_order) = source.group_order else {
        return DirectScanoutEffectDisposition::UnknownOrder;
    };

    if effect_group_order < source_group_order {
        return if source.can_occlude {
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        } else {
            DirectScanoutEffectDisposition::UnknownOrder
        };
    }
    if effect_group_order > source_group_order {
        return DirectScanoutEffectDisposition::ContributingAboveSource;
    }

    if instance.anchor_scope == EffectAnchorScope::VisualGroup {
        return match instance.anchor {
            EffectAnchor::BeforeSurface(_) if source.can_occlude => {
                DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
            }
            EffectAnchor::BeforeSurface(_) => DirectScanoutEffectDisposition::UnknownOrder,
            EffectAnchor::ReplaceSurface(_) | EffectAnchor::AfterSurface(_) => {
                DirectScanoutEffectDisposition::ContributingAtSource
            }
            EffectAnchor::OutputPostProcess => DirectScanoutEffectDisposition::OutputPostProcess,
        };
    }

    let Some(source_surface_order) = source.surface_order else {
        return DirectScanoutEffectDisposition::UnknownOrder;
    };
    let Some(anchor_surface_order) = anchor_surface_order else {
        return DirectScanoutEffectDisposition::UnknownOrder;
    };
    if anchor_surface_order < source_surface_order {
        return if source.can_occlude {
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        } else {
            DirectScanoutEffectDisposition::UnknownOrder
        };
    }
    if anchor_surface_order > source_surface_order {
        return DirectScanoutEffectDisposition::ContributingAboveSource;
    }
    match instance.anchor {
        EffectAnchor::BeforeSurface(_) if source.can_occlude => {
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        }
        EffectAnchor::BeforeSurface(_) => DirectScanoutEffectDisposition::UnknownOrder,
        EffectAnchor::ReplaceSurface(_) | EffectAnchor::AfterSurface(_) => {
            DirectScanoutEffectDisposition::ContributingAtSource
        }
        EffectAnchor::OutputPostProcess => DirectScanoutEffectDisposition::OutputPostProcess,
    }
}

/// Default on for the local deployment; explicit 0 restores identity-only
/// admission. Physical scale/crop qualification remains pending.
pub fn direct_geometry_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TYPHON_DIRECT_GEOMETRY").is_none_or(|v| v == "1")
            && std::env::var_os("TYPHON_VIRTUAL_RESOLUTION").is_none()
    })
}

pub(crate) fn direct_offload_geometry(
    buffer: BufferSize, output: BufferSize, scale: u32,
    transform: wl_output::Transform,
    source: Option<ViewportSourceRect>, destination: Option<BufferSize>,
) -> Result<crate::native::kms::AtomicPlaneGeometry, DirectScanoutSceneRejection> {
    use crate::native::kms::AtomicPlaneGeometry;
    use crate::compositor::geometry::{SurfaceBufferMapping, SurfaceGeometryRect, SurfaceMappingError};
    let rotation = match transform {
        wl_output::Transform::Normal => drm_sys::DRM_MODE_ROTATE_0,
        wl_output::Transform::_90 => drm_sys::DRM_MODE_ROTATE_270,
        wl_output::Transform::_180 => drm_sys::DRM_MODE_ROTATE_180,
        wl_output::Transform::_270 => drm_sys::DRM_MODE_ROTATE_90,
        wl_output::Transform::Flipped => drm_sys::DRM_MODE_ROTATE_0 | drm_sys::DRM_MODE_REFLECT_X,
        wl_output::Transform::Flipped90 => drm_sys::DRM_MODE_ROTATE_90 | drm_sys::DRM_MODE_REFLECT_X,
        wl_output::Transform::Flipped180 => drm_sys::DRM_MODE_ROTATE_180 | drm_sys::DRM_MODE_REFLECT_X,
        wl_output::Transform::Flipped270 => drm_sys::DRM_MODE_ROTATE_270 | drm_sys::DRM_MODE_REFLECT_X,
        _ => return Err(DirectScanoutSceneRejection::BufferTransformUnsupported),
    };
    let mapping = SurfaceBufferMapping::new(buffer, scale, transform,
        source.map(|s| SurfaceGeometryRect::new(s.x, s.y, s.width, s.height)), destination)
        .map_err(|error| match error {
            SurfaceMappingError::BufferScaleNotIntegral => DirectScanoutSceneRejection::BufferScaleUnsupported,
            _ => DirectScanoutSceneRejection::ViewportSourceNonIdentity,
        })?;
    if mapping.surface_extent() != output {
        return Err(DirectScanoutSceneRejection::ViewportDestinationNonIdentity);
    }
    let (x, y, w, h) = mapping.integer_raw_source()
        .ok_or(DirectScanoutSceneRejection::ViewportSourceNonIdentity)?;
    AtomicPlaneGeometry::cropped_source_to_output(buffer.width, buffer.height,
        x, y, w, h, output.width, output.height)
        .and_then(|geometry| geometry.with_rotation(rotation))
        .map_err(|_| DirectScanoutSceneRejection::ViewportSourceNonIdentity)
}

pub(crate) fn direct_scanout_viewport_compatibility(
    buffer_size: BufferSize,
    output_size: BufferSize,
    buffer_scale: u32,
    buffer_transform: wl_output::Transform,
    viewport_source: Option<ViewportSourceRect>,
    viewport_destination: Option<BufferSize>,
) -> Result<DirectScanoutViewportCompatibility, DirectScanoutSceneRejection> {
    if buffer_size != output_size {
        return Err(DirectScanoutSceneRejection::BufferSizeMismatch);
    }
    direct_scanout_probe_viewport_compatibility(
        buffer_size,
        output_size,
        buffer_scale,
        buffer_transform,
        viewport_source,
        viewport_destination,
    )
}

pub(crate) fn direct_scanout_probe_viewport_compatibility(
    buffer_size: BufferSize,
    output_size: BufferSize,
    buffer_scale: u32,
    buffer_transform: wl_output::Transform,
    viewport_source: Option<ViewportSourceRect>,
    viewport_destination: Option<BufferSize>,
) -> Result<DirectScanoutViewportCompatibility, DirectScanoutSceneRejection> {
    if buffer_scale != 1 {
        return Err(DirectScanoutSceneRejection::BufferScaleUnsupported);
    }
    if buffer_transform != wl_output::Transform::Normal {
        return Err(DirectScanoutSceneRejection::BufferTransformUnsupported);
    }

    if let Some(source) = viewport_source {
        let identity = source.x.is_finite()
            && source.y.is_finite()
            && source.width.is_finite()
            && source.height.is_finite()
            && source.x == 0.0
            && source.y == 0.0
            && source.width == f64::from(buffer_size.width)
            && source.height == f64::from(buffer_size.height);
        if !identity {
            return Err(DirectScanoutSceneRejection::ViewportSourceNonIdentity);
        }
    }
    if let Some(destination) = viewport_destination
        && destination != output_size
    {
        return Err(DirectScanoutSceneRejection::ViewportDestinationNonIdentity);
    }

    Ok(DirectScanoutViewportCompatibility {
        identity: true,
        metadata_present: viewport_source.is_some() || viewport_destination.is_some(),
    })
}

pub(crate) fn direct_scanout_probe_blockers_allow_scaling(
    blockers: &DirectScanoutSceneBlockers,
) -> bool {
    blockers.reasons() == [DirectScanoutSceneRejection::BufferSizeMismatch]
}

#[cfg(test)]
pub(crate) const fn direct_scanout_scene_rejection_for_flags(
    overlays_visible: bool,
    popup_visible: bool,
) -> Option<DirectScanoutSceneRejection> {
    if overlays_visible {
        Some(DirectScanoutSceneRejection::OverlayVisible)
    } else if popup_visible {
        Some(DirectScanoutSceneRejection::PopupVisible)
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) const fn direct_scanout_scene_rejection_for_effects(
    summary: crate::compositor::EffectSceneSummary,
) -> Option<DirectScanoutSceneRejection> {
    if summary.requires_composition && summary.visible_instance_count > 0 {
        Some(DirectScanoutSceneRejection::EffectRequiresComposition)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_offload_geometry_accepts_exact_fullscreen_scaling_and_integer_crop() {
        let buffer = BufferSize::new(1920, 1080).unwrap();
        let output = BufferSize::new(1280, 720).unwrap();
        let normal = wl_output::Transform::Normal;
        let geometry = direct_offload_geometry(buffer, output, 1, normal, None, Some(output)).unwrap();
        assert_eq!(geometry.src_w, 1920 << 16);
        assert_eq!(geometry.crtc_w, 1280);
        let crop = ViewportSourceRect { x: 320.0, y: 180.0, width: 1280.0, height: 720.0 };
        assert_eq!(direct_offload_geometry(buffer, output, 1, normal, Some(crop), None).unwrap().src_x, 320 << 16);
        assert!(direct_offload_geometry(buffer, output, 1, normal, None, None).is_err());
        assert!(direct_offload_geometry(buffer, output, 1, normal, Some(ViewportSourceRect { x: 320.5, ..crop }), Some(output)).is_err());
        assert!(direct_offload_geometry(buffer, output, 1, normal, Some(ViewportSourceRect { x: 700.0, ..crop }), Some(output)).is_err());
        assert!(direct_offload_geometry(buffer, output, 2, normal, None, Some(output)).is_ok());
        assert!(direct_offload_geometry(buffer, output, 1, wl_output::Transform::_90, None, Some(output)).is_ok());
    }
    #[test]
    fn direct_geometry_transform_matches_renderer_for_all_eight_orientations() {
        use crate::compositor::geometry::{SurfaceBufferMapping, SurfaceGeometryRect};
        use wl_output::Transform::*;
        use drm_sys::*;
        let buffer = BufferSize::new(240, 160).unwrap();
        let output = BufferSize::new(120, 80).unwrap();
        let crop = ViewportSourceRect { x: 3.5, y: 8.0, width: 51.0, height: 33.0 };
        for transform in [Normal, _90, _180, _270, Flipped, Flipped90, Flipped180, Flipped270] {
            for scale in [1, 2] {
                let mut source = crop;
                // A half logical pixel is integral in raw pixels at scale 2.
                if scale == 1 { source.x = 3.0; }
                let geometry = direct_offload_geometry(buffer, output, scale, transform, Some(source), Some(output)).unwrap();
                let mapping = SurfaceBufferMapping::new(buffer, scale, transform,
                    Some(SurfaceGeometryRect::new(source.x, source.y, source.width, source.height)), Some(output)).unwrap();
                let uv = mapping.source_uv_quad().unwrap();
                let raw_width = (geometry.src_w >> 16) as f64;
                let raw_height = (geometry.src_h >> 16) as f64;
                let mut actual = [None; 4];
                // Independent forward transform using drm_rect_rotate's
                // reflection-before-counterclockwise-rotation semantics.
                for (raw_x, raw_y) in [(0.0,0.0),(0.0,raw_height),(raw_width,raw_height),(raw_width,0.0)] {
                    let x = if geometry.rotation & DRM_MODE_REFLECT_X != 0 { raw_width - raw_x } else { raw_x };
                    let y = if geometry.rotation & DRM_MODE_REFLECT_Y != 0 { raw_height - raw_y } else { raw_y };
                    let (u,v) = match geometry.rotation & 15 {
                        DRM_MODE_ROTATE_0 => (x/raw_width, y/raw_height),
                        DRM_MODE_ROTATE_90 => (y/raw_height, 1.0-x/raw_width),
                        DRM_MODE_ROTATE_180 => (1.0-x/raw_width,1.0-y/raw_height),
                        DRM_MODE_ROTATE_270 => (1.0-y/raw_height,x/raw_width),
                        _ => unreachable!(),
                    };
                    let i = match (u as u32,v as u32) {(0,0)=>0,(0,1)=>1,(1,1)=>2,(1,0)=>3,_=>unreachable!()};
                    actual[i] = Some([
                        ((geometry.src_x >> 16) as f64 + raw_x) / f64::from(buffer.width),
                        ((geometry.src_y >> 16) as f64 + raw_y) / f64::from(buffer.height),
                    ]);
                }
                for (actual, expected) in actual.into_iter().zip([uv.top_left,uv.bottom_left,uv.bottom_right,uv.top_right]) {
                    let actual = actual.unwrap();
                    for axis in 0..2 {
                        assert!((actual[axis]-f64::from(expected[axis])).abs() < 1e-6,
                            "{transform:?} scale {scale} {actual:?} {expected:?}");
                    }
                }
            }
        }
        assert!(direct_offload_geometry(buffer, output, 3, Normal, None, Some(output)).is_err());
        assert!(direct_offload_geometry(buffer, output, 0, Normal, None, Some(output)).is_err());
    }

    use crate::compositor::{EffectAnchorScope, EffectSceneOrder, VisualGroupId};
    use crate::effects::{
        EffectFrameDemand, EffectInstanceId, EffectParameterBlock, EffectProgramId, EffectRect,
        EffectRegion,
    };

    fn effect(
        anchor: EffectAnchor,
        anchor_scope: EffectAnchorScope,
        group: u32,
    ) -> crate::compositor::ResolvedEffectInstance {
        let region = EffectRegion::from_rect(EffectRect::new(0, 0, 10, 10).unwrap());
        crate::compositor::ResolvedEffectInstance {
            stable_backdrop_signature: None,
            composite_opacity: None,
            id: EffectInstanceId::new(1).unwrap(),
            program: EffectProgramId::new(2).unwrap(),
            anchor,
            region: region.clone(),
            target_bounds: EffectRect::new(0, 0, 10, 10).unwrap(),
            parameter_block: EffectParameterBlock::default(),
            coverage: None,
            signature: 0,
            frame_demand: EffectFrameDemand::OnDamage,
            visual_group: VisualGroupId::new(group),
            anchor_scope,
            backdrop_reuse: crate::compositor::EffectBackdropReuse::Exact,
            scene_order: EffectSceneOrder::for_anchor(anchor),
        }
    }

    fn source() -> DirectScanoutEffectSource {
        DirectScanoutEffectSource {
            group_order: Some(2),
            surface_order: Some(1),
            can_occlude: true,
        }
    }

    #[test]
    fn scaled_probe_viewport_accepts_only_full_source_full_output_identity_state() {
        let source = BufferSize::new(1600, 900).unwrap();
        let output = BufferSize::new(1920, 1080).unwrap();
        assert!(
            direct_scanout_probe_viewport_compatibility(
                source,
                output,
                1,
                wl_output::Transform::Normal,
                Some(ViewportSourceRect {
                    x: 0.0,
                    y: 0.0,
                    width: 1600.0,
                    height: 900.0,
                }),
                Some(output),
            )
            .is_ok()
        );

        assert_eq!(
            direct_scanout_probe_viewport_compatibility(
                source,
                output,
                2,
                wl_output::Transform::Normal,
                None,
                None,
            ),
            Err(DirectScanoutSceneRejection::BufferScaleUnsupported)
        );
        assert_eq!(
            direct_scanout_probe_viewport_compatibility(
                source,
                output,
                1,
                wl_output::Transform::_90,
                None,
                None,
            ),
            Err(DirectScanoutSceneRejection::BufferTransformUnsupported)
        );
        assert_eq!(
            direct_scanout_probe_viewport_compatibility(
                source,
                output,
                1,
                wl_output::Transform::Normal,
                Some(ViewportSourceRect {
                    x: 1.0,
                    y: 0.0,
                    width: 1599.0,
                    height: 900.0,
                }),
                None,
            ),
            Err(DirectScanoutSceneRejection::ViewportSourceNonIdentity)
        );
        assert_eq!(
            direct_scanout_probe_viewport_compatibility(
                source,
                output,
                1,
                wl_output::Transform::Normal,
                None,
                Some(BufferSize::new(1800, 1000).unwrap()),
            ),
            Err(DirectScanoutSceneRejection::ViewportDestinationNonIdentity)
        );
    }

    #[test]
    fn only_buffer_size_mismatch_is_relaxed_for_the_probe() {
        let eligible = DirectScanoutSceneBlockers {
            reasons: vec![DirectScanoutSceneRejection::BufferSizeMismatch],
        };
        assert!(direct_scanout_probe_blockers_allow_scaling(&eligible));
        for blocker in [
            DirectScanoutSceneRejection::OverlayVisible,
            DirectScanoutSceneRejection::PopupVisible,
            DirectScanoutSceneRejection::EffectRequiresComposition,
            DirectScanoutSceneRejection::ServerSideDecorationVisible,
            DirectScanoutSceneRejection::AnimationTransform,
            DirectScanoutSceneRejection::LifecycleAnimation,
            DirectScanoutSceneRejection::WindowExitAnimation,
            DirectScanoutSceneRejection::PresentationOpacity,
            DirectScanoutSceneRejection::PresentationClip,
            DirectScanoutSceneRejection::VisualClipPresent,
            DirectScanoutSceneRejection::ResizePreviewActive,
        ] {
            let mut blocked = eligible.clone();
            blocked.push(blocker);
            assert!(!direct_scanout_probe_blockers_allow_scaling(&blocked));
        }
        assert!(!direct_scanout_probe_blockers_allow_scaling(
            &DirectScanoutSceneBlockers::default()
        ));
    }

    #[test]
    fn source_relative_effect_order_uses_scope_and_anchor_phase() {
        let source = source();
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::BeforeSurface(20),
                    EffectAnchorScope::Surface,
                    2,
                ),
                source,
                Some(1),
            ),
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::ReplaceSurface(20),
                    EffectAnchorScope::Surface,
                    2,
                ),
                source,
                Some(1),
            ),
            DirectScanoutEffectDisposition::ContributingAtSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::AfterSurface(20),
                    EffectAnchorScope::Surface,
                    2
                ),
                source,
                Some(1),
            ),
            DirectScanoutEffectDisposition::ContributingAtSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::BeforeSurface(10),
                    EffectAnchorScope::Surface,
                    2
                ),
                source,
                Some(0),
            ),
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::BeforeSurface(30),
                    EffectAnchorScope::Surface,
                    2
                ),
                source,
                Some(2),
            ),
            DirectScanoutEffectDisposition::ContributingAboveSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::BeforeSurface(10),
                    EffectAnchorScope::VisualGroup,
                    2,
                ),
                source,
                None,
            ),
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::ReplaceSurface(10),
                    EffectAnchorScope::VisualGroup,
                    2,
                ),
                source,
                None,
            ),
            DirectScanoutEffectDisposition::ContributingAtSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::AfterSurface(10),
                    EffectAnchorScope::VisualGroup,
                    1
                ),
                source,
                None,
            ),
            DirectScanoutEffectDisposition::OccludedByOpaqueScanoutSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::AfterSurface(30),
                    EffectAnchorScope::Surface,
                    3
                ),
                source,
                Some(0),
            ),
            DirectScanoutEffectDisposition::ContributingAboveSource
        );
        assert_eq!(
            classify_direct_scanout_effect(
                &effect(
                    EffectAnchor::BeforeSurface(10),
                    EffectAnchorScope::Surface,
                    1
                ),
                DirectScanoutEffectSource {
                    group_order: None,
                    ..source
                },
                Some(0),
            ),
            DirectScanoutEffectDisposition::UnknownOrder
        );
    }
}
