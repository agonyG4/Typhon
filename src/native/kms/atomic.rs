use smallvec::SmallVec;

use super::{
    AtomicConnectorProperties, AtomicCrtcProperties, AtomicCursorPlaneProperties, AtomicKmsError,
    AtomicKmsErrorKind, AtomicOverlayPlaneProperties, AtomicPlaneProperties, AtomicPlaneRole,
    BlobId, ConnectorId, ConnectorPropertyId, CrtcId, CrtcPropertyId, DrmFormatModifierPair,
    DrmObjectKind, FramebufferId, PageFlipToken, PlaneId, PlanePropertyId,
};
use std::sync::atomic::{AtomicBool, Ordering};

static CONTENT_TYPE_FALLBACK_DIAGNOSTIC_EMITTED: AtomicBool = AtomicBool::new(false);

pub const DRM_FORMAT_ARGB8888: u32 = u32::from_le_bytes(*b"AR24");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AtomicCursorVisualState {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    pub width: u32,
    pub height: u32,
    pub framebuffer_id: Option<u32>,
    pub image_generation: u64,
}

impl AtomicCursorVisualState {
    pub const fn hidden(width: u32, height: u32) -> Self {
        Self {
            visible: false,
            x: 0,
            y: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            width,
            height,
            framebuffer_id: None,
            image_generation: 0,
        }
    }

    pub fn kms_equivalent(&self, other: &Self) -> bool {
        if !self.visible && !other.visible {
            return true;
        }
        self.visible == other.visible
            && self.x == other.x
            && self.y == other.y
            && self.hotspot_x == other.hotspot_x
            && self.hotspot_y == other.hotspot_y
            && self.width == other.width
            && self.height == other.height
            && self.framebuffer_id == other.framebuffer_id
            && self.image_generation == other.image_generation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneType {
    Overlay,
    Primary,
    Cursor,
    Unknown(u64),
}

pub const fn cursor_dimension_from_capability(value: Option<u64>) -> u32 {
    match value {
        Some(value) if value > 0 && value <= u32::MAX as u64 => value as u32,
        _ => 64,
    }
}

pub(crate) fn plane_type_from_value(value: u64) -> PlaneType {
    match u32::try_from(value).ok() {
        Some(drm_sys::DRM_PLANE_TYPE_OVERLAY) => PlaneType::Overlay,
        Some(drm_sys::DRM_PLANE_TYPE_PRIMARY) => PlaneType::Primary,
        Some(drm_sys::DRM_PLANE_TYPE_CURSOR) => PlaneType::Cursor,
        _ => PlaneType::Unknown(value),
    }
}

pub(crate) fn select_cursor_format_modifier(
    scanout_formats: &[DrmFormatModifierPair],
    legacy_formats: &[u32],
) -> Option<DrmFormatModifierPair> {
    scanout_formats
        .iter()
        .copied()
        .filter(|pair| pair.fourcc == DRM_FORMAT_ARGB8888)
        .min_by_key(|pair| (pair.modifier != 0, pair.modifier))
        .or_else(|| {
            legacy_formats
                .contains(&DRM_FORMAT_ARGB8888)
                .then_some(DrmFormatModifierPair {
                    fourcc: DRM_FORMAT_ARGB8888,
                    modifier: 0,
                })
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaneCandidate {
    pub id: PlaneId,
    pub plane_type: PlaneType,
    pub possible_crtcs: u32,
    pub formats: Vec<u32>,
    pub current_crtc: Option<CrtcId>,
}

pub fn select_primary_plane(
    candidates: &[PlaneCandidate],
    crtc_index: usize,
    crtc: CrtcId,
    framebuffer_format: u32,
) -> Result<&PlaneCandidate, AtomicKmsError> {
    let mask = 1u32.checked_shl(u32::try_from(crtc_index).unwrap_or(u32::MAX));
    let Some(mask) = mask else {
        return Err(AtomicKmsError::new(
            AtomicKmsErrorKind::NoCompatiblePrimaryPlane,
            "selected CRTC index cannot be represented in possible_crtcs",
        ));
    };
    candidates
        .iter()
        .filter(|candidate| candidate.plane_type == PlaneType::Primary)
        .filter(|candidate| candidate.possible_crtcs & mask != 0)
        .filter(|candidate| candidate.formats.contains(&framebuffer_format))
        .filter(|candidate| candidate.current_crtc.is_none_or(|current| current == crtc))
        .min_by_key(|candidate| (candidate.current_crtc != Some(crtc), candidate.id))
        .ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::NoCompatiblePrimaryPlane,
                format!(
                    "no primary plane supports CRTC index {crtc_index} and format {framebuffer_format:#010x}"
                ),
            )
        })
}

pub fn select_cursor_plane(
    candidates: &[PlaneCandidate],
    crtc_index: usize,
    crtc: CrtcId,
    framebuffer_format: u32,
    primary_plane: PlaneId,
) -> Option<&PlaneCandidate> {
    let mask = 1u32.checked_shl(u32::try_from(crtc_index).ok()?)?;
    candidates
        .iter()
        .filter(|candidate| candidate.plane_type == PlaneType::Cursor)
        .filter(|candidate| candidate.id != primary_plane)
        .filter(|candidate| candidate.possible_crtcs & mask != 0)
        .filter(|candidate| candidate.formats.contains(&framebuffer_format))
        .filter(|candidate| candidate.current_crtc.is_none_or(|current| current == crtc))
        .min_by_key(|candidate| (candidate.current_crtc != Some(crtc), candidate.id))
}

/// One overlay-plane change carried by an atomic commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicOverlayUpdate {
    /// Scan `framebuffer` out on the overlay plane at `geometry`.
    Attach {
        plane_id: PlaneId,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
    },
    /// Detach the overlay plane from the CRTC.
    Detach { plane_id: PlaneId },
}

impl AtomicOverlayUpdate {
    pub const fn plane_id(self) -> PlaneId {
        match self {
            Self::Attach { plane_id, .. } | Self::Detach { plane_id } => plane_id,
        }
    }
}

/// Overlay planes usable by `crtc`, lowest plane id first. The primary and
/// cursor planes are never returned even if the driver mislabels them.
pub fn select_overlay_planes(
    candidates: &[PlaneCandidate],
    crtc_index: usize,
    crtc: CrtcId,
    primary_plane: PlaneId,
    cursor_plane: Option<PlaneId>,
) -> Vec<&PlaneCandidate> {
    let Some(mask) = u32::try_from(crtc_index)
        .ok()
        .and_then(|index| 1u32.checked_shl(index))
    else {
        return Vec::new();
    };
    let mut overlays: Vec<&PlaneCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.plane_type == PlaneType::Overlay)
        .filter(|candidate| candidate.id != primary_plane && Some(candidate.id) != cursor_plane)
        .filter(|candidate| candidate.possible_crtcs & mask != 0)
        .filter(|candidate| candidate.current_crtc.is_none_or(|current| current == crtc))
        .collect();
    overlays.sort_by_key(|candidate| (candidate.current_crtc != Some(crtc), candidate.id));
    overlays
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AtomicPlaneGeometry {
    /// DRM rotation/reflection bitmask; source rect remains in raw pixels.
    pub rotation: u32,
    pub src_x: u64,
    pub src_y: u64,
    pub src_w: u64,
    pub src_h: u64,
    pub crtc_x: u64,
    pub crtc_y: u64,
    pub crtc_w: u64,
    pub crtc_h: u64,
}

pub trait ModeBlobIo {
    fn create_mode_blob(&self, mode: &drm_sys::drm_mode_modeinfo)
    -> Result<BlobId, AtomicKmsError>;

    fn destroy_mode_blob(&self, blob: BlobId) -> Result<(), AtomicKmsError>;
}

#[derive(Debug)]
pub struct ModeBlob<I: ModeBlobIo> {
    io: Option<I>,
    id: BlobId,
}

impl<I: ModeBlobIo> ModeBlob<I> {
    pub fn create(io: I, mode: &drm_sys::drm_mode_modeinfo) -> Result<Self, AtomicKmsError> {
        let id = io.create_mode_blob(mode)?;
        Ok(Self { io: Some(io), id })
    }

    pub const fn id(&self) -> BlobId {
        self.id
    }

    pub fn disarm(&mut self) {
        self.io = None;
    }
}

#[cfg(test)]
mod mode_blob_session_tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    #[derive(Debug)]
    struct FakeBlobIo(Rc<Cell<usize>>);

    impl ModeBlobIo for FakeBlobIo {
        fn create_mode_blob(
            &self,
            _mode: &drm_sys::drm_mode_modeinfo,
        ) -> Result<BlobId, AtomicKmsError> {
            Ok(BlobId::new(7).unwrap())
        }

        fn destroy_mode_blob(&self, _blob: BlobId) -> Result<(), AtomicKmsError> {
            self.0.set(self.0.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn disarmed_mode_blob_drop_performs_no_drm_io() {
        let destroys = Rc::new(Cell::new(0));
        let mut blob = ModeBlob::create(
            FakeBlobIo(Rc::clone(&destroys)),
            &drm_sys::drm_mode_modeinfo::default(),
        )
        .unwrap();
        blob.disarm();
        drop(blob);

        assert_eq!(destroys.get(), 0);
    }
}

impl<I: ModeBlobIo> Drop for ModeBlob<I> {
    fn drop(&mut self) {
        let Some(io) = self.io.as_ref() else {
            return;
        };
        if let Err(error) = io.destroy_mode_blob(self.id) {
            eprintln!(
                "atomic KMS: failed to destroy mode blob {}: {error}",
                self.id.get()
            );
        }
    }
}

impl AtomicPlaneGeometry {
    /// The source rectangle is representable without fractional pixels.
    pub fn has_integer_source(self) -> bool {
        self.src_w != 0 && self.src_h != 0
            && (self.src_x | self.src_y | self.src_w | self.src_h) & 0xffff == 0
            && [self.src_x, self.src_y, self.src_w, self.src_h].into_iter()
                .all(|value| value <= u64::from(u32::MAX))
    }

    pub fn is_untransformed_one_to_one(self) -> bool {
        self.rotation == drm_sys::DRM_MODE_ROTATE_0
            && self.has_integer_source()
            && self.crtc_w.checked_mul(65536) == Some(self.src_w)
            && self.crtc_h.checked_mul(65536) == Some(self.src_h)
    }

    pub fn with_rotation(mut self, rotation: u32) -> Result<Self, AtomicKmsError> {
        let mask = drm_sys::DRM_MODE_ROTATE_0 | drm_sys::DRM_MODE_ROTATE_90
            | drm_sys::DRM_MODE_ROTATE_180 | drm_sys::DRM_MODE_ROTATE_270;
        if (rotation & mask).count_ones() != 1
            || rotation & !(mask | drm_sys::DRM_MODE_REFLECT_X | drm_sys::DRM_MODE_REFLECT_Y) != 0
        {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::InvalidGeometry,
                "invalid plane rotation bitmask"));
        }
        self.rotation = rotation;
        Ok(self)
    }

    pub fn fullscreen(width: u32, height: u32) -> Result<Self, AtomicKmsError> {
        Self::full_source_to_output(width, height, width, height)
    }

    /// Full-frame primary geometry for a composed frame shown on `mode`: the
    /// identity when the frame is the mode size, display scaling otherwise.
    pub fn for_mode(
        width: u32,
        height: u32,
        mode: &drm_sys::drm_mode_modeinfo,
    ) -> Result<Self, AtomicKmsError> {
        Self::full_source_to_output(
            width,
            height,
            u32::from(mode.hdisplay),
            u32::from(mode.vdisplay),
        )
    }

    /// A buffer of `width` x `height` shown 1:1 with its top-left corner at
    /// (`x`, `y`) on the CRTC. The overlay-plane geometry of a promoted window.
    pub fn window_at(x: u32, y: u32, width: u32, height: u32) -> Result<Self, AtomicKmsError> {
        let mut geometry = Self::full_source_to_output(width, height, width, height)?;
        geometry.crtc_x = u64::from(x);
        geometry.crtc_y = u64::from(y);
        Ok(geometry)
    }

    /// The `width` x `height` region of a buffer starting at (`src_x`, `src_y`),
    /// shown 1:1 with its top-left corner at (`x`, `y`) on the CRTC. A promoted
    /// window's interior when its rounded border stays on the primary plane.
    pub fn window_region(
        src_x: u32,
        src_y: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<Self, AtomicKmsError> {
        let mut geometry = Self::window_at(x, y, width, height)?;
        geometry.src_x = source_extent_16_16(src_x, "x")?;
        geometry.src_y = source_extent_16_16(src_y, "y")?;
        Ok(geometry)
    }

    /// Integer pixel crop mapped onto the complete output. Validate source
    /// bounds before encoding the DRM unsigned 16.16 coordinates.
    pub fn cropped_source_to_output(
        buffer_width: u32, buffer_height: u32,
        x: u32, y: u32, width: u32, height: u32,
        output_width: u32, output_height: u32,
    ) -> Result<Self, AtomicKmsError> {
        if x.checked_add(width).is_none_or(|end| end > buffer_width)
            || y.checked_add(height).is_none_or(|end| end > buffer_height)
        {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::InvalidGeometry,
                "atomic crop exceeds buffer bounds"));
        }
        let mut geometry = Self::full_source_to_output(width, height, output_width, output_height)?;
        geometry.src_x = source_extent_16_16(x, "x")?;
        geometry.src_y = source_extent_16_16(y, "y")?;
        Ok(geometry)
    }

    pub fn full_source_to_output(
        source_width: u32,
        source_height: u32,
        output_width: u32,
        output_height: u32,
    ) -> Result<Self, AtomicKmsError> {
        if source_width == 0 || source_height == 0 || output_width == 0 || output_height == 0 {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::InvalidGeometry,
                "atomic plane geometry must be nonzero",
            ));
        }
        let src_w = source_extent_16_16(source_width, "width")?;
        let src_h = source_extent_16_16(source_height, "height")?;
        Ok(Self {
            rotation: drm_sys::DRM_MODE_ROTATE_0,
            src_x: 0,
            src_y: 0,
            src_w,
            src_h,
            crtc_x: 0,
            crtc_y: 0,
            crtc_w: u64::from(output_width),
            crtc_h: u64::from(output_height),
        })
    }
}

fn source_extent_16_16(dimension: u32, axis: &str) -> Result<u64, AtomicKmsError> {
    u64::from(dimension)
        .checked_shl(16)
        .filter(|value| *value <= u64::from(u32::MAX))
        .ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::InvalidGeometry,
                format!("atomic source {axis} overflows unsigned 16.16"),
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AtomicObjectId {
    Connector(ConnectorId),
    Crtc(CrtcId),
    Plane(PlaneId, AtomicPlaneRole),
    ColorOp(u32),
}

impl AtomicObjectId {
    const fn raw(self) -> u32 {
        match self {
            Self::Connector(id) => id.get(),
            Self::Crtc(id) => id.get(),
            Self::Plane(id, _) => id.get(),
            Self::ColorOp(id) => id,
        }
    }

    const fn kind(self) -> DrmObjectKind {
        match self {
            Self::Connector(_) => DrmObjectKind::Connector,
            Self::Crtc(_) => DrmObjectKind::Crtc,
            Self::Plane(_, AtomicPlaneRole::Primary) => DrmObjectKind::PrimaryPlane,
            Self::Plane(_, AtomicPlaneRole::Cursor) => DrmObjectKind::CursorPlane,
            Self::Plane(_, AtomicPlaneRole::Overlay) => DrmObjectKind::OverlayPlane,
            Self::ColorOp(_) => DrmObjectKind::ColorOp,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicRequest {
    assignments: SmallVec<[((AtomicObjectId, u32), u64); 32]>,
}

impl AtomicRequest {
    pub fn new() -> Self {
        Self {
            assignments: SmallVec::new(),
        }
    }

    pub fn set_connector(
        &mut self,
        object: ConnectorId,
        property: ConnectorPropertyId,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        self.set(AtomicObjectId::Connector(object), property.0.get(), value)
    }

    pub fn set_connector_content_type(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        content_type: &str,
    ) -> Result<bool, AtomicKmsError> {
        let Some((property, value)) = Self::resolve_connector_content_type(pipeline, content_type) else {
            return Ok(false);
        };
        self.set_connector(pipeline.connector, property, value)?;
        Ok(true)
    }

    fn resolve_connector_content_type(
        pipeline: &AtomicPipelineProperties,
        content_type: &str,
    ) -> Option<(ConnectorPropertyId, u64)> {
        let property = pipeline.connector_props.content_type?;
        let value = pipeline
            .connector_props
            .content_type_value(content_type)
            .or_else(|| {
                if content_type != "Graphics"
                    && !CONTENT_TYPE_FALLBACK_DIAGNOSTIC_EMITTED.swap(true, Ordering::Relaxed)
                {
                    eprintln!(
                        "KMS connector Content Type enum {content_type:?} is unavailable; falling back to Graphics"
                    );
                }
                pipeline.connector_props.content_type_value("Graphics")
            });
        value.map(|value| (property, value))
    }

    /// Add the requested CRTC VRR state to this presentation request.
    /// Missing optional properties safely leave the request unchanged.
    pub fn set_crtc_vrr_enabled(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        enabled: bool,
    ) -> Result<bool, AtomicKmsError> {
        let Some(property) = pipeline.crtc_props.vrr_enabled else {
            return Ok(false);
        };
        self.set_crtc(pipeline.crtc, property, u64::from(enabled))?;
        Ok(true)
    }

    pub fn set_presentation_state(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        presentation_mode: crate::compositor::OutputPresentationMode,
        content_type: crate::compositor::DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        self.set_presentation_state_delta(pipeline, presentation_mode, content_type, None).map(|_| ())
    }

    /// Validate the full presentation intent, but avoid inserting confirmed
    /// persistent properties only to remove them before the real ioctl.
    pub(super) fn set_presentation_state_delta(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        presentation_mode: crate::compositor::OutputPresentationMode,
        content_type: crate::compositor::DrmContentType,
        confirmed: Option<(crate::compositor::OutputPresentationMode, crate::compositor::DrmContentType)>,
    ) -> Result<u8, AtomicKmsError> {
        let omitted = self.set_presentation_state_preserving_ctm(pipeline, presentation_mode, content_type, confirmed)?;
        // Legacy behavior remains unchanged.
        self.set_managed_crtc_ctm(pipeline)?;
        Ok(omitted)
    }

    /// Modern color sessions own a frozen CRTC color baseline. Do not
    /// implicitly sample or change that independently managed transform.
    pub(super) fn set_presentation_state_preserving_ctm(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        presentation_mode: crate::compositor::OutputPresentationMode,
        content_type: crate::compositor::DrmContentType,
        confirmed: Option<(crate::compositor::OutputPresentationMode, crate::compositor::DrmContentType)>,
    ) -> Result<u8, AtomicKmsError> {
        use crate::native::refresh_control::{RefreshControlRequest, RefreshControlPlan, RefreshControlRejection};
        let request = if presentation_mode.uses_vrr() { RefreshControlRequest::Variable } else { RefreshControlRequest::Fixed };
        let plan = pipeline.refresh_control_capabilities().resolve(request).map_err(|reason| match reason {
            RefreshControlRejection::ConnectorUnsupported => AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "Adaptive presentation requires a live connector vrr_capable value of true",
            ),
            RefreshControlRejection::CrtcControlMissing => AtomicKmsError::new(
                AtomicKmsErrorKind::MissingProperty,
                "Adaptive presentation requires the CRTC VRR_ENABLED property",
            ),
            RefreshControlRejection::ExactRateUnsupported => AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "Explicit refresh-rate control is unavailable",
            ),
        })?;
        let confirmed = confirmed.filter(|(mode, _)| !mode.is_async() && !presentation_mode.is_async());
        let mut omitted = 0;
        if let Some((property, value)) = Self::resolve_connector_content_type(pipeline, content_type.as_str()) {
            if confirmed.is_some_and(|(_, old)| old == content_type)
                && self.assignment_index(AtomicObjectId::Connector(pipeline.connector), property.0.get()).is_err()
            {
                omitted += 1;
            } else {
                self.set_connector(pipeline.connector, property, value)?;
            }
        }
        if let Some(property) = pipeline.crtc_props.vrr_enabled {
            if confirmed.is_some_and(|(old, _)| old.uses_vrr() == presentation_mode.uses_vrr())
                && self.assignment_index(AtomicObjectId::Crtc(pipeline.crtc), property.0.get()).is_err()
            {
                omitted += 1;
            } else {
                self.set_crtc(pipeline.crtc, property, u64::from(plan == RefreshControlPlan::PageflipDriven))?;
            }
        }
        Ok(omitted)
    }

    /// Remove only persistent presentation properties already established by
    /// a matching pageflip. The caller must own the same output epoch.
    /// Build and validate the complete request first, so this is not a
    /// shortcut around VRR capability or connector enum validation.
    #[cfg(test)]
    pub(super) fn omit_confirmed_presentation_properties(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        mode: crate::compositor::OutputPresentationMode,
        content: crate::compositor::DrmContentType,
        confirmed: (
            crate::compositor::OutputPresentationMode,
            crate::compositor::DrmContentType,
        ),
    ) -> u8 {
        let mut omitted = 0;
        if mode.is_async() || confirmed.0.is_async() {
            return 0;
        }
        if mode.uses_vrr() == confirmed.0.uses_vrr()
            && let Some(property) = pipeline.crtc_props.vrr_enabled
            && let Ok(index) =
                self.assignment_index(AtomicObjectId::Crtc(pipeline.crtc), property.0.get())
        {
            self.assignments.remove(index);
            omitted += 1;
        }
        if content == confirmed.1
            && let Some(property) = pipeline.connector_props.content_type
            && let Ok(index) = self.assignment_index(
                AtomicObjectId::Connector(pipeline.connector),
                property.0.get(),
            )
        {
            self.assignments.remove(index);
            omitted += 1;
        }
        omitted
    }

    /// Carry the compositor-managed white point CTM, once one was requested.
    pub fn set_managed_crtc_ctm(
        &mut self,
        pipeline: &AtomicPipelineProperties,
    ) -> Result<bool, AtomicKmsError> {
        let (Some(property), Some(blob)) =
            (pipeline.crtc_props.ctm, super::color::managed_crtc_ctm())
        else {
            return Ok(false);
        };
        self.set_crtc(pipeline.crtc, property, blob)?;
        Ok(true)
    }

    pub fn set_crtc(
        &mut self,
        object: CrtcId,
        property: CrtcPropertyId,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        self.set(AtomicObjectId::Crtc(object), property.0.get(), value)
    }

    pub fn set_plane(
        &mut self,
        object: PlaneId,
        property: PlanePropertyId,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        self.set(
            AtomicObjectId::Plane(object, AtomicPlaneRole::Primary),
            property.0.get(),
            value,
        )
    }

    /// Clears `FB_DAMAGE_CLIPS` on a plane whose whole state this request
    /// sets. The kernel keeps the blob across commits, so one left by the
    /// previous DRM master (another compositor before a VT switch) would
    /// otherwise limit what the driver updates. KWin does the same
    /// (`d04cc48dd`).
    pub fn clear_plane_damage_clips(
        &mut self,
        plane: PlaneId,
        plane_props: &AtomicPlaneProperties,
    ) -> Result<(), AtomicKmsError> {
        match plane_props.damage_clips {
            Some(property) => self.set_plane(plane, property, 0),
            None => Ok(()),
        }
    }

    pub fn set_cursor_plane(
        &mut self,
        object: PlaneId,
        property: PlanePropertyId,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        self.set(
            AtomicObjectId::Plane(object, AtomicPlaneRole::Cursor),
            property.0.get(),
            value,
        )
    }

    pub fn set_overlay_plane(
        &mut self,
        object: PlaneId,
        property: PlanePropertyId,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        self.set(
            AtomicObjectId::Plane(object, AtomicPlaneRole::Overlay),
            property.0.get(),
            value,
        )
    }

    /// Set a complete, resolved YCbCr plane color state. Never guess absent
    /// enum values, and leave the transaction unchanged if either property
    /// cannot be assigned. Shared by future TEST_ONLY and real submissions.
    pub fn append_plane_yuv_color(
        &mut self,
        plane: PlaneId,
        role: AtomicPlaneRole,
        props: &AtomicPlaneProperties,
        conversion: crate::render_backend::yuv::Yuv420Conversion,
    ) -> Result<(), AtomicKmsError> {
        if role == AtomicPlaneRole::Cursor {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "cursor plane cannot use YUV color state",
            ));
        }
        let color = props.yuv_color_assignment(conversion).ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "plane lacks exact YUV matrix/range enum values",
            )
        })?;
        let object = AtomicObjectId::Plane(plane, role);
        let pairs = [color.encoding, color.range];
        if pairs[0].0 == pairs[1].0
            || pairs
                .iter()
                .any(|(p, _)| self.assignment_index(object, p.0.get()).is_ok())
        {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DuplicateAssignment,
                "duplicate YUV plane color assignment",
            ));
        }
        for (property, value) in pairs {
            self.set(object, property.0.get(), value)?;
        }
        Ok(())
    }

    /// Restore full-range RGB on a plane after using YUV or inheriting state
    /// from another DRM master. No write when the driver lacks the enum.
    pub fn append_plane_rgb_full_range(
        &mut self,
        plane: PlaneId,
        role: AtomicPlaneRole,
        props: &AtomicPlaneProperties,
    ) -> Result<bool, AtomicKmsError> {
        let Some((property, value)) = props.rgb_full_range_assignment() else {
            return Ok(false);
        };
        self.set(AtomicObjectId::Plane(plane, role), property.0.get(), value)?;
        Ok(true)
    }

    /// Scan `framebuffer` out on an overlay plane at `geometry`. Does not touch
    /// the primary plane; combine with a primary flip in the same commit.
    pub fn append_overlay_plane(
        &mut self,
        crtc: CrtcId,
        overlay: &AtomicOverlayPlaneProperties,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
        in_fence_fd: Option<i32>,
    ) -> Result<(), AtomicKmsError> {
        let props = &overlay.property_ids;
        let plane = overlay.plane_id;
        geometry.with_rotation(geometry.rotation)?;
        if !props.supports_rotation(geometry.rotation) {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                "overlay plane does not advertise requested rotation"));
        }
        self.set_overlay_plane(plane, props.fb_id, u64::from(framebuffer.get()))?;
        self.set_overlay_plane(plane, props.crtc_id, u64::from(crtc.get()))?;
        self.set_overlay_plane(plane, props.src_x, geometry.src_x)?;
        self.set_overlay_plane(plane, props.src_y, geometry.src_y)?;
        self.set_overlay_plane(plane, props.src_w, geometry.src_w)?;
        self.set_overlay_plane(plane, props.src_h, geometry.src_h)?;
        self.set_overlay_plane(plane, props.crtc_x, geometry.crtc_x)?;
        self.set_overlay_plane(plane, props.crtc_y, geometry.crtc_y)?;
        self.set_overlay_plane(plane, props.crtc_w, geometry.crtc_w)?;
        self.set_overlay_plane(plane, props.crtc_h, geometry.crtc_h)?;
        if let Some(damage_clips) = props.damage_clips {
            self.set_overlay_plane(plane, damage_clips, 0)?;
        }
        if let Some(rotation) = props.rotation {
            self.set_overlay_plane(plane, rotation, u64::from(geometry.rotation))?;
        }
        if let Some(fd) = in_fence_fd {
            let property = props.in_fence_fd.ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    "overlay plane is missing required IN_FENCE_FD",
                )
            })?;
            let value = u64::try_from(fd).map_err(|_| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    "overlay input fence FD is negative",
                )
            })?;
            self.set_overlay_plane(plane, property, value)?;
        }
        Ok(())
    }

    /// Validate the complete write set before appending any overlay writes.
    pub fn append_overlay_updates(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        updates: &[AtomicOverlayUpdate],
    ) -> Result<(), AtomicKmsError> {
        let mut resolved = SmallVec::<[&AtomicOverlayPlaneProperties; 4]>::new();
        for (index, update) in updates.iter().enumerate() {
            let id = update.plane_id();
            if id == pipeline.plane
                || pipeline.cursor_plane.as_ref().is_some_and(|cursor| cursor.plane_id == id.get())
            {
                return Err(AtomicKmsError::new(AtomicKmsErrorKind::MissingObject, "invalid overlay plane in batch"));
            }
            let overlay = pipeline.overlay_planes.iter().find(|plane| plane.plane_id == id)
                .ok_or_else(|| AtomicKmsError::new(AtomicKmsErrorKind::MissingObject, "invalid overlay plane in batch"))?;
            if updates[..index].iter().any(|previous| previous.plane_id() == id) {
                return Err(AtomicKmsError::new(AtomicKmsErrorKind::DuplicateAssignment, "duplicate overlay plane in batch"));
            }
            if let AtomicOverlayUpdate::Attach { geometry, .. } = update {
                geometry.with_rotation(geometry.rotation)?;
                if !overlay.property_ids.supports_rotation(geometry.rotation) {
                    return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                        "overlay plane does not advertise requested rotation"));
                }
            }
            resolved.push(overlay);
        }
        for (&update, overlay) in updates.iter().zip(resolved) {
            self.append_resolved_overlay_update(pipeline.crtc, overlay, update)?;
        }
        Ok(())
    }

    /// Apply `update` to the matching overlay plane of `pipeline`. Fails with
    /// `MissingObject` when the pipeline does not expose that plane.
    pub fn append_overlay_update(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        update: AtomicOverlayUpdate,
    ) -> Result<(), AtomicKmsError> {
        let overlay = pipeline
            .overlay_planes
            .iter()
            .find(|overlay| overlay.plane_id == update.plane_id())
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingObject,
                    format!("pipeline has no overlay plane {}", update.plane_id().get()),
                )
            })?;
        self.append_resolved_overlay_update(pipeline.crtc, overlay, update)
    }

    fn append_resolved_overlay_update(
        &mut self, crtc: CrtcId, overlay: &AtomicOverlayPlaneProperties, update: AtomicOverlayUpdate,
    ) -> Result<(), AtomicKmsError> {
        match update {
            AtomicOverlayUpdate::Attach {
                framebuffer,
                geometry,
                ..
            } => self.append_overlay_plane(crtc, overlay, framebuffer, geometry, None),
            AtomicOverlayUpdate::Detach { .. } => self.append_overlay_disable(overlay),
        }
    }

    /// Detach an overlay plane from the CRTC.
    pub fn append_overlay_disable(
        &mut self,
        overlay: &AtomicOverlayPlaneProperties,
    ) -> Result<(), AtomicKmsError> {
        self.set_overlay_plane(overlay.plane_id, overlay.property_ids.fb_id, 0)?;
        self.set_overlay_plane(overlay.plane_id, overlay.property_ids.crtc_id, 0)
    }

    fn set(
        &mut self,
        object: AtomicObjectId,
        property: u32,
        value: u64,
    ) -> Result<(), AtomicKmsError> {
        match self.assignment_index(object, property) {
            Ok(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DuplicateAssignment,
                format!(
                    "duplicate atomic assignment object={} property={property}",
                    object.raw()
                ),
            )),
            Err(index) => {
                self.assignments.insert(index, ((object, property), value));
                Ok(())
            }
        }
    }

    fn assignment_index(&self, object: AtomicObjectId, property: u32) -> Result<usize, usize> {
        self.assignments
            .binary_search_by_key(&(object, property), |(key, _)| *key)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initial_modeset(
        connector: ConnectorId,
        crtc: CrtcId,
        plane: PlaneId,
        connector_props: &AtomicConnectorProperties,
        crtc_props: &AtomicCrtcProperties,
        plane_props: &AtomicPlaneProperties,
        mode_blob: BlobId,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::new();
        request.set_connector(connector, connector_props.crtc_id, u64::from(crtc.get()))?;
        request.set_crtc(crtc, crtc_props.mode_id, u64::from(mode_blob.get()))?;
        request.set_crtc(crtc, crtc_props.active, 1)?;
        if let Some(property) = crtc_props.vrr_enabled {
            request.set_crtc(crtc, property, 0)?;
        }
        request.set_plane(plane, plane_props.fb_id, u64::from(framebuffer.get()))?;
        request.set_plane(plane, plane_props.crtc_id, u64::from(crtc.get()))?;
        request.set_plane(plane, plane_props.src_x, geometry.src_x)?;
        request.set_plane(plane, plane_props.src_y, geometry.src_y)?;
        request.set_plane(plane, plane_props.src_w, geometry.src_w)?;
        request.set_plane(plane, plane_props.src_h, geometry.src_h)?;
        request.set_plane(plane, plane_props.crtc_x, geometry.crtc_x)?;
        request.set_plane(plane, plane_props.crtc_y, geometry.crtc_y)?;
        request.set_plane(plane, plane_props.crtc_w, geometry.crtc_w)?;
        request.set_plane(plane, plane_props.crtc_h, geometry.crtc_h)?;
        request.clear_plane_damage_clips(plane, plane_props)?;
        Ok(request)
    }

    pub fn initial_modeset_for_pipeline(
        pipeline: &AtomicPipelineProperties,
        mode_blob: BlobId,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::initial_modeset(
            pipeline.connector,
            pipeline.crtc,
            pipeline.plane,
            &pipeline.connector_props,
            &pipeline.crtc_props,
            &pipeline.plane_props,
            mode_blob,
            framebuffer,
            geometry,
        )?;
        append_cursor_plane_state(&mut request, pipeline, cursor)?;
        Ok(request)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resume_modeset(
        connector: ConnectorId,
        crtc: CrtcId,
        plane: PlaneId,
        connector_props: &AtomicConnectorProperties,
        crtc_props: &AtomicCrtcProperties,
        plane_props: &AtomicPlaneProperties,
        mode_blob: BlobId,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
    ) -> Result<Self, AtomicKmsError> {
        Self::initial_modeset(
            connector,
            crtc,
            plane,
            connector_props,
            crtc_props,
            plane_props,
            mode_blob,
            framebuffer,
            geometry,
        )
    }

    pub fn resume_modeset_for_pipeline(
        pipeline: &AtomicPipelineProperties,
        mode_blob: BlobId,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        Self::initial_modeset_for_pipeline(pipeline, mode_blob, framebuffer, geometry, cursor)
    }

    pub fn primary_flip(
        plane: PlaneId,
        fb_property: PlanePropertyId,
        framebuffer: FramebufferId,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::new();
        request.set_plane(plane, fb_property, u64::from(framebuffer.get()))?;
        Ok(request)
    }

    pub fn primary_flip_with_geometry(
        pipeline: &AtomicPipelineProperties,
        framebuffer: FramebufferId,
        geometry: AtomicPlaneGeometry,
    ) -> Result<Self, AtomicKmsError> {
        let mut request =
            Self::primary_flip(pipeline.plane, pipeline.plane_props.fb_id, framebuffer)?;
        request.set_primary_geometry(pipeline, geometry)?;
        Ok(request)
    }

    pub(super) fn set_primary_geometry(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        geometry: AtomicPlaneGeometry,
    ) -> Result<(), AtomicKmsError> {
        geometry.with_rotation(geometry.rotation)?;
        if !pipeline.plane_props.supports_rotation(geometry.rotation) {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                "primary plane does not advertise requested rotation"));
        }
        self.set_plane(
            pipeline.plane,
            pipeline.plane_props.crtc_id,
            u64::from(pipeline.crtc.get()),
        )?;
        self.set_plane(pipeline.plane, pipeline.plane_props.src_x, geometry.src_x)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.src_y, geometry.src_y)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.src_w, geometry.src_w)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.src_h, geometry.src_h)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.crtc_x, geometry.crtc_x)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.crtc_y, geometry.crtc_y)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.crtc_w, geometry.crtc_w)?;
        self.set_plane(pipeline.plane, pipeline.plane_props.crtc_h, geometry.crtc_h)?;
        self.clear_plane_damage_clips(pipeline.plane, &pipeline.plane_props)?;
        if let Some(rotation) = pipeline.plane_props.rotation {
            self.set_plane(
                pipeline.plane,
                rotation,
                u64::from(geometry.rotation),
            )?;
        }
        Ok(())
    }

    pub fn primary_flip_with_cursor(
        pipeline: &AtomicPipelineProperties,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let mut request =
            Self::primary_flip(pipeline.plane, pipeline.plane_props.fb_id, framebuffer)?;
        append_cursor_plane_state(&mut request, pipeline, cursor)?;
        Ok(request)
    }

    pub fn primary_flip_with_cursor_and_out_fence(
        pipeline: &AtomicPipelineProperties,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
        out_fence_ptr: Option<*mut i32>,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::primary_flip_with_cursor(pipeline, framebuffer, cursor)?;
        if let (Some(property), Some(pointer)) = (pipeline.crtc_props.out_fence_ptr, out_fence_ptr)
        {
            request.set_crtc(pipeline.crtc, property, pointer as u64)?;
        }
        Ok(request)
    }

    /// Build a plane-only request without touching primary, CRTC or
    /// connector state. The caller must prove that the currently displayed
    /// primary remains visually valid and retain every overlay lease until
    /// a matching pageflip. Request construction alone is not that proof.
    pub fn overlay_only(
        pipeline: &AtomicPipelineProperties,
        updates: &[AtomicOverlayUpdate],
    ) -> Result<Self, AtomicKmsError> {
        if updates.is_empty() {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::InvalidGeometry,
                "empty overlay-only request",
            ));
        }
        let mut request = Self::new();
        request.append_overlay_updates(pipeline, updates)?;
        Ok(request)
    }

    /// Combined plane-only request; no primary or CRTC mutation.
    pub fn overlay_cursor(
        pipeline: &AtomicPipelineProperties, updates: &[AtomicOverlayUpdate],
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::overlay_only(pipeline, updates)?;
        if pipeline.cursor_plane.is_none() {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::MissingObject, "overlay cursor bundle has no cursor plane"));
        }
        append_cursor_plane_state(&mut request, pipeline, cursor)?;
        Ok(request)
    }

    pub fn cursor_only(
        pipeline: &AtomicPipelineProperties,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let mut request = Self::new();
        append_cursor_plane_state(&mut request, pipeline, cursor)?;
        Ok(request)
    }

    /// Only a confirmed identical visible image can use the position fast path.
    pub(super) fn cursor_motion_delta(
        pipeline: &AtomicPipelineProperties,
        cursor: Option<&AtomicCursorVisualState>,
        confirmed: Option<&AtomicCursorVisualState>,
    ) -> Result<(Self, u8), AtomicKmsError> {
        let mut request = Self::new();
        let omitted = request.append_cursor_motion_delta(pipeline, cursor, confirmed)?;
        Ok((request, omitted))
    }

    /// Append an independently confirmed cursor delta to a primary request.
    /// This shares the exact same qualification as the cursor-only path.
    pub(super) fn append_cursor_motion_delta(
        &mut self, pipeline: &AtomicPipelineProperties,
        cursor: Option<&AtomicCursorVisualState>,
        confirmed: Option<&AtomicCursorVisualState>,
    ) -> Result<u8, AtomicKmsError> {
        if let (Some(next), Some(old), Some(plane)) = (cursor, confirmed, pipeline.cursor_plane.as_ref()) {
            let mut previous = *old;
            previous.x = next.x;
            previous.y = next.y;
            if next.visible && old.visible && previous == *next
                && let AtomicCursorPlaneAssignment::Enabled { crtc_x, crtc_y, .. } =
                    cursor_plane_assignment(pipeline, Some(next))?
                && let AtomicCursorPlaneAssignment::Enabled { crtc_x: old_x, crtc_y: old_y, .. } =
                    cursor_plane_assignment(pipeline, Some(old))?
                && (crtc_x != old_x || crtc_y != old_y)
            {
                let props = &plane.property_ids;
                self.set_cursor_plane(plane.plane_id(), props.crtc_x, crtc_x)?;
                self.set_cursor_plane(plane.plane_id(), props.crtc_y, crtc_y)?;
                let omitted = 8 + u8::from(props.rotation.is_some())
                    + u8::from(plane.alpha_maximum.is_some() && props.alpha.is_some())
                    + u8::from(plane.pixel_blend_mode_premultiplied.is_some() && props.pixel_blend_mode.is_some());
                return Ok(omitted);
            }
        }
        append_cursor_plane_state(self, pipeline, cursor)?;
        Ok(0)
    }

    pub fn primary_flip_with_fences(
        pipeline: &AtomicPipelineProperties,
        framebuffer: FramebufferId,
        in_fence_fd: i32,
        out_fence_ptr: Option<*mut i32>,
    ) -> Result<Self, AtomicKmsError> {
        let in_fence_property = pipeline.plane_props.in_fence_fd.ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingProperty,
                "primary plane is missing required IN_FENCE_FD",
            )
        })?;
        let mut request =
            Self::primary_flip(pipeline.plane, pipeline.plane_props.fb_id, framebuffer)?;
        request.set_plane(
            pipeline.plane,
            in_fence_property,
            u64::try_from(in_fence_fd).map_err(|_| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    "Atomic input fence FD is negative",
                )
            })?,
        )?;
        if let (Some(property), Some(pointer)) = (pipeline.crtc_props.out_fence_ptr, out_fence_ptr)
        {
            request.set_crtc(pipeline.crtc, property, pointer as u64)?;
        }
        Ok(request)
    }

    /// A cursor acquire is distinct from the primary plane's input fence.
    /// Never attach it to a disabled or absent cursor assignment.
    pub fn set_cursor_input_fence(
        &mut self, pipeline: &AtomicPipelineProperties,
        cursor: Option<&AtomicCursorVisualState>, fd: i32,
    ) -> Result<(), AtomicKmsError> {
        if fd < 0 || !matches!(cursor_plane_assignment(pipeline, cursor)?, AtomicCursorPlaneAssignment::Enabled { .. }) {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported, "cursor fence requires an enabled plane and valid fd"));
        }
        let plane = pipeline.cursor_plane.as_ref().ok_or_else(|| AtomicKmsError::new(AtomicKmsErrorKind::MissingProperty, "missing cursor plane"))?;
        let property = plane.property_ids.in_fence_fd.ok_or_else(|| AtomicKmsError::new(AtomicKmsErrorKind::MissingProperty, "cursor plane is missing IN_FENCE_FD"))?;
        self.set_cursor_plane(plane.plane_id(), property, fd as u64)
    }

    pub fn set_initial_input_fence(
        &mut self,
        pipeline: &AtomicPipelineProperties,
        in_fence_fd: i32,
    ) -> Result<(), AtomicKmsError> {
        let property = pipeline.plane_props.in_fence_fd.ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingProperty,
                "primary plane is missing required IN_FENCE_FD",
            )
        })?;
        let value = u64::try_from(in_fence_fd).map_err(|_| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingProperty,
                "initial Atomic input fence FD is negative",
            )
        })?;
        self.set_plane(pipeline.plane, property, value)
    }

    pub fn set_test_input_fence_none(
        &mut self,
        pipeline: &AtomicPipelineProperties,
    ) -> Result<(), AtomicKmsError> {
        if let Some(property) = pipeline.plane_props.in_fence_fd {
            self.set_plane(pipeline.plane, property, u64::MAX)?;
        }
        Ok(())
    }

    pub fn safe_disable(pipeline: &AtomicPipelineProperties) -> Result<Self, AtomicKmsError> {
        let mut request = Self::new();
        request.set_connector(pipeline.connector, pipeline.connector_props.crtc_id, 0)?;
        request.set_crtc(pipeline.crtc, pipeline.crtc_props.active, 0)?;
        request.set_crtc(pipeline.crtc, pipeline.crtc_props.mode_id, 0)?;
        if let Some(property) = pipeline.crtc_props.vrr_enabled {
            request.set_crtc(pipeline.crtc, property, 0)?;
        }
        request.set_plane(pipeline.plane, pipeline.plane_props.fb_id, 0)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.crtc_id, 0)?;
        append_cursor_plane_state(&mut request, pipeline, None)?;
        for overlay in &pipeline.overlay_planes {
            request.append_overlay_disable(overlay)?;
        }
        Ok(request)
    }

    /// Low-frequency color-state construction. Preflight in a staged
    /// request so collisions never leave a partially appended transform.
    pub(super) fn append_color_program(
        &mut self,
        plane: PlaneId,
        role: AtomicPlaneRole,
        writes: &[super::color_program::BoundWrite],
    ) -> Result<(), AtomicKmsError> {
        use super::color_program::ColorObject;
        let mut staged = self.clone();
        for write in writes {
            let object = match write.object {
                ColorObject::Plane(id) if id == plane => AtomicObjectId::Plane(id, role),
                ColorObject::Op(id) if id != 0 => AtomicObjectId::ColorOp(id),
                _ => return Err(AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy,
                    "invalid color program object")),
            };
            if staged.assignments.iter().any(|((existing, _), _)|
                existing.raw() == object.raw() && *existing != object)
            {
                return Err(AtomicKmsError::new(AtomicKmsErrorKind::DuplicateAssignment,
                    "color program conflicts with another object role"));
            }
            staged.set(object, write.property.get(), write.value)?;
        }
        *self = staged;
        Ok(())
    }

    /// Inspect frozen per-plane writes without serializing or copying them.
    pub(super) fn plane_writes(&self) -> impl Iterator<Item = (PlaneId, AtomicPlaneRole, u32, u64)> + '_ {
        self.assignments.iter().filter_map(|((object, property), value)| match object {
            AtomicObjectId::Plane(plane, role) => Some((*plane, *role, *property, *value)),
            _ => None,
        })
    }

    pub fn assignment_count(&self) -> usize {
        self.assignments.len()
    }

    pub fn touches_object_kind(&self, kind: DrmObjectKind) -> bool {
        self.assignments
            .iter()
            .any(|((object, _), _)| object.kind() == kind)
    }

    pub fn serialize(&self) -> SerializedAtomicRequest {
        let inline = self.serialize_inline();
        SerializedAtomicRequest {
            objects: inline.objects.into_vec(),
            property_counts: inline.property_counts.into_vec(),
            properties: inline.properties.into_vec(),
            values: inline.values.into_vec(),
        }
    }

    // Keep the public Vec-based inspection API, but avoid allocating its
    // four arrays for the normal ioctl path. Larger modesets spill safely.
    pub(super) fn serialize_inline(&self) -> InlineAtomicRequest {
        let mut objects = SmallVec::new();
        let mut property_counts = SmallVec::new();
        let mut properties = SmallVec::new();
        let mut values = SmallVec::new();
        let mut current_object = None;
        for ((object, property), value) in &self.assignments {
            if current_object != Some(*object) {
                current_object = Some(*object);
                objects.push(object.raw());
                property_counts.push(0);
            }
            *property_counts
                .last_mut()
                .expect("object was just inserted") += 1;
            properties.push(*property);
            values.push(*value);
        }
        InlineAtomicRequest {
            objects,
            property_counts,
            properties,
            values,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AtomicPipelineProperties {
    pub connector: ConnectorId,
    pub crtc: CrtcId,
    pub plane: PlaneId,
    pub connector_props: AtomicConnectorProperties,
    pub crtc_props: AtomicCrtcProperties,
    pub plane_props: AtomicPlaneProperties,
    pub cursor_plane: Option<AtomicCursorPlaneProperties>,
    /// Overlay planes that can scan out client buffers for this CRTC, lowest
    /// plane id first. Empty when the driver exposes none.
    pub overlay_planes: Vec<AtomicOverlayPlaneProperties>,
    /// Display scaling of the primary plane when the composed frame is not
    /// the mode size (virtual resolution). The cursor plane is placed in CRTC
    /// coordinates, so its position follows this scaling; its image does not.
    pub primary_scaling: Option<AtomicPrimaryScaling>,
}

impl AtomicPipelineProperties {
    pub fn refresh_control_capabilities(&self) -> crate::native::refresh_control::RefreshControlCapabilities {
        crate::native::refresh_control::RefreshControlCapabilities {
            connector_vrr: self.connector_props.vrr_capable.is_some()
                && self.connector_props.vrr_capable_value == Some(1),
            crtc_vrr: self.crtc_props.vrr_enabled.is_some(),
            passive_connector: self.connector_props.passive_vrr_capable.is_some()
                && self.connector_props.passive_vrr_capable_value == Some(1),
            passive_crtc: self.crtc_props.passive_vrr_disabled.is_some(),
        }
    }
}

/// Primary-plane scaling from a composed frame size to the CRTC mode size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicPrimaryScaling {
    source_width: u32,
    source_height: u32,
    output_width: u32,
    output_height: u32,
}

impl AtomicPrimaryScaling {
    /// Scaling for a frame of `source` size shown on a mode of `output` size;
    /// `None` when the sizes match or any dimension is zero.
    pub fn new(source: (u32, u32), output: (u32, u32)) -> Option<Self> {
        let scaling = Self {
            source_width: source.0,
            source_height: source.1,
            output_width: output.0,
            output_height: output.1,
        };
        (source != output && source.0 > 0 && source.1 > 0 && output.0 > 0 && output.1 > 0)
            .then_some(scaling)
    }

    pub const fn source_size(self) -> (u32, u32) {
        (self.source_width, self.source_height)
    }

    pub const fn output_size(self) -> (u32, u32) {
        (self.output_width, self.output_height)
    }

    /// Maps a frame-space position into CRTC space, rounding to nearest.
    pub fn map_position(self, x: i32, y: i32) -> (i32, i32) {
        (
            map_axis(x, self.source_width, self.output_width),
            map_axis(y, self.source_height, self.output_height),
        )
    }
}

fn map_axis(value: i32, source: u32, output: u32) -> i32 {
    let source = i64::from(source);
    let scaled = i64::from(value) * i64::from(output);
    let rounded = if scaled >= 0 {
        (scaled + source / 2) / source
    } else {
        (scaled - source / 2) / source
    };
    rounded.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtomicCursorPlaneAssignment {
    Unavailable,
    Disabled {
        plane_id: u32,
    },
    Enabled {
        plane_id: u32,
        framebuffer_id: u32,
        crtc_id: u32,
        src_x: u64,
        src_y: u64,
        src_w: u64,
        src_h: u64,
        crtc_x: u64,
        crtc_y: u64,
        pointer_x: i32,
        pointer_y: i32,
        plane_origin_x: i32,
        plane_origin_y: i32,
        crtc_w: u64,
        crtc_h: u64,
        hotspot_x: i32,
        hotspot_y: i32,
        width: u32,
        height: u32,
        image_generation: u64,
        rotation: Option<(PlanePropertyId, u64)>,
        alpha: Option<(PlanePropertyId, u64)>,
        pixel_blend_mode: Option<(PlanePropertyId, u64)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicCursorPlaneSnapshot {
    pub fb_id: u64,
    pub crtc_id: u64,
    pub src_x: u64,
    pub src_y: u64,
    pub src_w: u64,
    pub src_h: u64,
    pub crtc_x: u64,
    pub crtc_y: u64,
    pub crtc_w: u64,
    pub crtc_h: u64,
    pub alpha: Option<u64>,
    pub pixel_blend_mode: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicPipelineSnapshot {
    pub connector_crtc_id: u64,
    pub connector_content_type: Option<u64>,
    pub crtc_active: u64,
    pub crtc_mode_id: u64,
    pub crtc_vrr_enabled: Option<u64>,
    pub plane_fb_id: u64,
    pub plane_crtc_id: u64,
    pub src_x: u64,
    pub src_y: u64,
    pub src_w: u64,
    pub src_h: u64,
    pub crtc_x: u64,
    pub crtc_y: u64,
    pub crtc_w: u64,
    pub crtc_h: u64,
    pub cursor: Option<AtomicCursorPlaneSnapshot>,
}

impl AtomicPipelineSnapshot {
    pub fn restore_request(
        self,
        pipeline: &AtomicPipelineProperties,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        let mut request = AtomicRequest::new();
        request.set_connector(
            pipeline.connector,
            pipeline.connector_props.crtc_id,
            self.connector_crtc_id,
        )?;
        if let (Some(property), Some(value)) = (
            pipeline.connector_props.content_type,
            self.connector_content_type,
        ) {
            request.set_connector(pipeline.connector, property, value)?;
        }
        request.set_crtc(pipeline.crtc, pipeline.crtc_props.active, self.crtc_active)?;
        request.set_crtc(
            pipeline.crtc,
            pipeline.crtc_props.mode_id,
            self.crtc_mode_id,
        )?;
        if let (Some(property), Some(value)) =
            (pipeline.crtc_props.vrr_enabled, self.crtc_vrr_enabled)
        {
            request.set_crtc(pipeline.crtc, property, value)?;
        }
        request.set_plane(pipeline.plane, pipeline.plane_props.fb_id, self.plane_fb_id)?;
        request.set_plane(
            pipeline.plane,
            pipeline.plane_props.crtc_id,
            self.plane_crtc_id,
        )?;
        request.set_plane(pipeline.plane, pipeline.plane_props.src_x, self.src_x)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.src_y, self.src_y)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.src_w, self.src_w)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.src_h, self.src_h)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.crtc_x, self.crtc_x)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.crtc_y, self.crtc_y)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.crtc_w, self.crtc_w)?;
        request.set_plane(pipeline.plane, pipeline.plane_props.crtc_h, self.crtc_h)?;
        append_cursor_plane_snapshot(&mut request, pipeline, self.cursor)?;
        Ok(request)
    }
}

impl AtomicCursorPlaneProperties {
    const fn plane_id(&self) -> PlaneId {
        // Discovery rejects zero object IDs before constructing this value.
        PlaneId::new(self.plane_id).expect("cursor plane ID is nonzero")
    }
}

fn append_cursor_plane_snapshot(
    request: &mut AtomicRequest,
    pipeline: &AtomicPipelineProperties,
    snapshot: Option<AtomicCursorPlaneSnapshot>,
) -> Result<(), AtomicKmsError> {
    let Some((cursor, snapshot)) = pipeline.cursor_plane.as_ref().zip(snapshot) else {
        return Ok(());
    };
    let plane = cursor.plane_id();
    let props = &cursor.property_ids;
    request.set_cursor_plane(plane, props.fb_id, snapshot.fb_id)?;
    request.set_cursor_plane(plane, props.crtc_id, snapshot.crtc_id)?;
    request.set_cursor_plane(plane, props.src_x, snapshot.src_x)?;
    request.set_cursor_plane(plane, props.src_y, snapshot.src_y)?;
    request.set_cursor_plane(plane, props.src_w, snapshot.src_w)?;
    request.set_cursor_plane(plane, props.src_h, snapshot.src_h)?;
    request.set_cursor_plane(plane, props.crtc_x, snapshot.crtc_x)?;
    request.set_cursor_plane(plane, props.crtc_y, snapshot.crtc_y)?;
    request.set_cursor_plane(plane, props.crtc_w, snapshot.crtc_w)?;
    request.set_cursor_plane(plane, props.crtc_h, snapshot.crtc_h)?;
    if let (Some(property), Some(value)) = (props.alpha, snapshot.alpha) {
        request.set_cursor_plane(plane, property, value)?;
    }
    if let (Some(property), Some(value)) = (props.pixel_blend_mode, snapshot.pixel_blend_mode) {
        request.set_cursor_plane(plane, property, value)?;
    }
    Ok(())
}

pub fn cursor_plane_assignment(
    pipeline: &AtomicPipelineProperties,
    cursor: Option<&AtomicCursorVisualState>,
) -> Result<AtomicCursorPlaneAssignment, AtomicKmsError> {
    let Some(cursor_plane) = pipeline.cursor_plane.as_ref() else {
        if cursor.is_some_and(|cursor| cursor.visible) {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "visible Atomic cursor requested without a compatible cursor plane",
            ));
        }
        return Ok(AtomicCursorPlaneAssignment::Unavailable);
    };
    let Some(cursor) = cursor.filter(|cursor| cursor.visible) else {
        return Ok(AtomicCursorPlaneAssignment::Disabled {
            plane_id: cursor_plane.plane_id().get(),
        });
    };
    let framebuffer_id = cursor.framebuffer_id.ok_or_else(|| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::MissingProperty,
            "visible Atomic cursor has no framebuffer",
        )
    })?;
    let src_w = u64::from(cursor.width).checked_shl(16).ok_or_else(|| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::InvalidGeometry,
            "cursor source width overflows unsigned 16.16",
        )
    })?;
    let src_h = u64::from(cursor.height).checked_shl(16).ok_or_else(|| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::InvalidGeometry,
            "cursor source height overflows unsigned 16.16",
        )
    })?;
    let props = &cursor_plane.property_ids;
    // The pointer is in composed-frame space; the cursor plane is placed in
    // CRTC space and shown unscaled, so only its position is mapped.
    let (crtc_pointer_x, crtc_pointer_y) = pipeline
        .primary_scaling
        .map_or((cursor.x, cursor.y), |scaling| {
            scaling.map_position(cursor.x, cursor.y)
        });
    let plane_origin_x = crtc_pointer_x.saturating_sub(cursor.hotspot_x);
    let plane_origin_y = crtc_pointer_y.saturating_sub(cursor.hotspot_y);
    Ok(AtomicCursorPlaneAssignment::Enabled {
        plane_id: cursor_plane.plane_id().get(),
        framebuffer_id,
        crtc_id: cursor_plane.crtc_id,
        src_x: 0,
        src_y: 0,
        src_w,
        src_h,
        crtc_x: i64::from(plane_origin_x) as u64,
        crtc_y: i64::from(plane_origin_y) as u64,
        pointer_x: cursor.x,
        pointer_y: cursor.y,
        plane_origin_x,
        plane_origin_y,
        crtc_w: u64::from(cursor.width),
        crtc_h: u64::from(cursor.height),
        hotspot_x: cursor.hotspot_x,
        hotspot_y: cursor.hotspot_y,
        width: cursor.width,
        height: cursor.height,
        image_generation: cursor.image_generation,
        rotation: props
            .rotation
            .map(|property| (property, u64::from(drm_sys::DRM_MODE_ROTATE_0))),
        alpha: cursor_plane
            .alpha_maximum
            .and_then(|value| props.alpha.map(|property| (property, value))),
        pixel_blend_mode: cursor_plane
            .pixel_blend_mode_premultiplied
            .and_then(|value| props.pixel_blend_mode.map(|property| (property, value))),
    })
}

pub fn append_cursor_plane_state(
    request: &mut AtomicRequest,
    pipeline: &AtomicPipelineProperties,
    cursor: Option<&AtomicCursorVisualState>,
) -> Result<(), AtomicKmsError> {
    let assignment = cursor_plane_assignment(pipeline, cursor)?;
    let Some(cursor_plane) = pipeline.cursor_plane.as_ref() else {
        debug_assert!(matches!(
            assignment,
            AtomicCursorPlaneAssignment::Unavailable
        ));
        return Ok(());
    };
    let plane = cursor_plane.plane_id();
    let props = &cursor_plane.property_ids;
    match assignment {
        AtomicCursorPlaneAssignment::Unavailable => Ok(()),
        AtomicCursorPlaneAssignment::Disabled { .. } => {
            request.set_cursor_plane(plane, props.fb_id, 0)?;
            request.set_cursor_plane(plane, props.crtc_id, 0)?;
            Ok(())
        }
        AtomicCursorPlaneAssignment::Enabled {
            framebuffer_id,
            crtc_id,
            src_x,
            src_y,
            src_w,
            src_h,
            crtc_x,
            crtc_y,
            crtc_w,
            crtc_h,
            rotation,
            alpha,
            pixel_blend_mode,
            ..
        } => {
            request.set_cursor_plane(plane, props.fb_id, u64::from(framebuffer_id))?;
            request.set_cursor_plane(plane, props.crtc_id, u64::from(crtc_id))?;
            request.set_cursor_plane(plane, props.src_x, src_x)?;
            request.set_cursor_plane(plane, props.src_y, src_y)?;
            request.set_cursor_plane(plane, props.src_w, src_w)?;
            request.set_cursor_plane(plane, props.src_h, src_h)?;
            request.set_cursor_plane(plane, props.crtc_x, crtc_x)?;
            request.set_cursor_plane(plane, props.crtc_y, crtc_y)?;
            request.set_cursor_plane(plane, props.crtc_w, crtc_w)?;
            request.set_cursor_plane(plane, props.crtc_h, crtc_h)?;
            if let Some((property, value)) = rotation {
                request.set_cursor_plane(plane, property, value)?;
            }
            if let Some((property, value)) = alpha {
                request.set_cursor_plane(plane, property, value)?;
            }
            if let Some((property, value)) = pixel_blend_mode {
                request.set_cursor_plane(plane, property, value)?;
            }
            Ok(())
        }
    }
}

impl Default for AtomicRequest {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub(super) struct InlineAtomicRequest {
    pub(super) objects: SmallVec<[u32; 8]>,
    pub(super) property_counts: SmallVec<[u32; 8]>,
    pub(super) properties: SmallVec<[u32; 32]>,
    pub(super) values: SmallVec<[u64; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SerializedAtomicRequest {
    pub objects: Vec<u32>,
    pub property_counts: Vec<u32>,
    pub properties: Vec<u32>,
    pub values: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicCommitFlags(u32);

impl AtomicCommitFlags {
    pub const fn for_presentation(
        mode: crate::compositor::OutputPresentationMode,
        test_only: bool,
    ) -> Self {
        match (mode.is_async(), test_only) {
            (true, true) => Self::test_only_async_page_flip(),
            (true, false) => Self::async_page_flip(),
            (false, true) => Self::test_only_no_modeset(),
            (false, false) => Self::page_flip(),
        }
    }

    pub const fn initial_test() -> Self {
        Self::test_only_allow_modeset()
    }

    pub const fn initial_real() -> Self {
        Self::allow_modeset()
    }

    pub const fn test_only_allow_modeset() -> Self {
        Self(drm_sys::DRM_MODE_ATOMIC_TEST_ONLY | drm_sys::DRM_MODE_ATOMIC_ALLOW_MODESET)
    }

    pub const fn allow_modeset() -> Self {
        Self(drm_sys::DRM_MODE_ATOMIC_ALLOW_MODESET)
    }

    pub const fn page_flip() -> Self {
        Self(drm_sys::DRM_MODE_ATOMIC_NONBLOCK | drm_sys::DRM_MODE_PAGE_FLIP_EVENT)
    }

    pub const fn async_page_flip() -> Self {
        Self(
            drm_sys::DRM_MODE_ATOMIC_NONBLOCK
                | drm_sys::DRM_MODE_PAGE_FLIP_EVENT
                | drm_sys::DRM_MODE_PAGE_FLIP_ASYNC,
        )
    }

    /// Blocking property-only update: no page-flip event, no modeset.
    pub const fn blocking_update() -> Self {
        Self(0)
    }

    pub const fn test_only_no_modeset() -> Self {
        Self(drm_sys::DRM_MODE_ATOMIC_TEST_ONLY)
    }

    pub const fn test_only_async_page_flip() -> Self {
        Self(drm_sys::DRM_MODE_ATOMIC_TEST_ONLY | drm_sys::DRM_MODE_PAGE_FLIP_ASYNC)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains_allow_modeset(self) -> bool {
        self.0 & drm_sys::DRM_MODE_ATOMIC_ALLOW_MODESET != 0
    }

    pub const fn contains_nonblock(self) -> bool {
        self.0 & drm_sys::DRM_MODE_ATOMIC_NONBLOCK != 0
    }

    pub const fn contains_pageflip_event(self) -> bool {
        self.0 & drm_sys::DRM_MODE_PAGE_FLIP_EVENT != 0
    }

    pub const fn contains_pageflip_async(self) -> bool {
        self.0 & drm_sys::DRM_MODE_PAGE_FLIP_ASYNC != 0
    }

    pub const fn contains_test_only(self) -> bool {
        self.0 & drm_sys::DRM_MODE_ATOMIC_TEST_ONLY != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicSubmission {
    pub request: AtomicRequest,
    pub flags: AtomicCommitFlags,
    pub user_data: u64,
}

impl AtomicSubmission {
    pub fn for_presentation(
        request: AtomicRequest,
        token: PageFlipToken,
        mode: crate::compositor::OutputPresentationMode,
        test_only: bool,
    ) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::for_presentation(mode, test_only),
            user_data: if test_only { 0 } else { token.get() },
        }
    }

    pub fn page_flip(request: AtomicRequest, token: PageFlipToken) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::page_flip(),
            user_data: token.get(),
        }
    }

    pub fn async_page_flip(request: AtomicRequest, token: PageFlipToken) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::async_page_flip(),
            user_data: token.get(),
        }
    }

    pub fn resume_modeset(request: AtomicRequest) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::allow_modeset(),
            user_data: 0,
        }
    }

    pub fn test_only(request: AtomicRequest) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::test_only_no_modeset(),
            user_data: 0,
        }
    }

    pub fn test_only_async_page_flip(request: AtomicRequest) -> Self {
        Self {
            request,
            flags: AtomicCommitFlags::test_only_async_page_flip(),
            user_data: 0,
        }
    }
}

#[cfg(test)]
mod inline_request_tests {
    use super::*;

    #[test]
    fn inline_atomic_request_matches_sorted_reference_and_spills_for_large_modesets() {
        use std::collections::BTreeMap;
        for count in [1u32, 4, 16, 32, 33, 100] {
            let mut request = AtomicRequest::new();
            let mut reference = BTreeMap::new();
            for n in (0..count).rev() {
                let object = AtomicObjectId::Plane(
                    PlaneId::new(1 + n % 10).unwrap(),
                    AtomicPlaneRole::Primary,
                );
                let key = (object, n + 1);
                request.set(key.0, key.1, u64::from(n) * 17).unwrap();
                reference.insert(key, u64::from(n) * 17);
                assert!(request.set(key.0, key.1, 999).is_err());
            }
            assert_eq!(
                request.assignments.as_slice(),
                reference.into_iter().collect::<Vec<_>>().as_slice()
            );
            assert_eq!(request.assignments.spilled(), count > 32);
            let inline = request.serialize_inline();
            let public = request.serialize();
            assert_eq!(inline.objects.as_slice(), public.objects.as_slice());
            assert_eq!(
                inline.property_counts.as_slice(),
                public.property_counts.as_slice()
            );
            assert_eq!(inline.properties.as_slice(), public.properties.as_slice());
            assert_eq!(inline.values.as_slice(), public.values.as_slice());
            assert_eq!(inline.properties.spilled(), count > 32);
            assert_eq!(inline.values.spilled(), count > 32);
        }
    }
}
