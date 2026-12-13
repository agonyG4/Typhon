use std::{
    os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd},
    time::Instant,
};

use crate::compositor::{DrmContentType, OutputPresentationMode};

use super::{
    AtomicCommitFlags, AtomicCommitSubmitter, AtomicConnectorProperties, AtomicCrtcProperties,
    AtomicCursorPlaneProperties, AtomicCursorPlaneSnapshot, AtomicCursorVisualState,
    AtomicFailureAction, AtomicFailurePhase, AtomicKmsError, AtomicKmsErrorKind,
    AtomicOverlayPlaneProperties, AtomicPipelineProperties, AtomicPipelineSnapshot,
    AtomicPlaneGeometry, AtomicPlaneProperties, AtomicPrimaryScaling, AtomicRequest,
    AtomicSubmission, BlobId, ConnectorId, CrtcId, DrmFormatModifierPair, DrmModeBlobIo,
    DrmObjectKind, DrmProperty, FramebufferId, KmsBackendKind, KmsPolicy, LegacyKmsBackend,
    ModeBlob, ModeBlobIo, PageFlipToken, PlaneCandidate, PlaneId, PlaneType, PropertySet,
    RestorationOutcome, cursor_dimension_from_capability, disable_atomic_client_capability,
    enable_atomic_client_capability, enable_universal_planes_client_capability, object_properties,
    parse_in_formats_blob, plane_type_from_value, property_blob, select_cursor_format_modifier,
    select_cursor_plane, select_overlay_planes, select_primary_plane, submit_atomic,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicOptionalCapabilities {
    pub vrr_enabled: bool,
    pub in_fence_fd: bool,
    pub out_fence_ptr: bool,
    pub framebuffer_damage_clips: bool,
    pub async_page_flip: bool,
}

#[derive(Debug)]
pub struct AtomicDiscovery {
    pub pipeline: AtomicPipelineProperties,
    pub snapshot: AtomicPipelineSnapshot,
    pub optional: AtomicOptionalCapabilities,
    pub framebuffer_format: u32,
    pub plane_possible_crtcs: u32,
    pub plane_formats: Vec<u32>,
    pub plane_scanout_formats: Vec<DrmFormatModifierPair>,
    pub plane_async_scanout_formats: Vec<DrmFormatModifierPair>,
    pub cursor_plane: Option<AtomicCursorPlaneProperties>,
    pub cursor_width: u32,
    pub cursor_height: u32,
}

impl AtomicDiscovery {
    /// The connector property is a capability bit, while CRTC VRR_ENABLED is
    /// the atomic control used by this backend. Both are required.
    pub fn vrr_capable(&self) -> bool {
        self.pipeline.refresh_control_capabilities().variable_supported()
    }

    /// Passive signalling is not a programmable instantaneous refresh rate.
    pub fn passive_vrr_capable(&self) -> bool {
        self.pipeline.refresh_control_capabilities().passive_signalling_supported()
    }

    pub(crate) fn refresh_live_pipeline_state(&mut self, refreshed: &AtomicDiscovery) {
        // Keep the original snapshot for final restoration. Only the live
        // properties used by current-generation runtime decisions are replaced.
        self.pipeline.connector_props = refreshed.pipeline.connector_props.clone();
        self.pipeline.crtc_props = refreshed.pipeline.crtc_props.clone();
        self.pipeline.cursor_plane = refreshed.pipeline.cursor_plane.clone();
        self.pipeline.overlay_planes = refreshed.pipeline.overlay_planes.clone();
        self.optional.vrr_enabled = refreshed.optional.vrr_enabled;
        self.cursor_plane = refreshed.cursor_plane.clone();
        self.cursor_width = refreshed.cursor_width;
        self.cursor_height = refreshed.cursor_height;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtomicDiscoveryRequest {
    connector: ConnectorId,
    crtc: CrtcId,
    framebuffer_format: u32,
}

#[derive(Debug)]
pub struct AtomicFlipRequest {
    pub framebuffer: FramebufferId,
    pub token: PageFlipToken,
    pub in_fence: OwnedFd,
    pub cursor: Option<AtomicCursorVisualState>,
    pub presentation_mode: OutputPresentationMode,
    pub content_type: DrmContentType,
}

#[derive(Debug)]
pub struct AtomicFlipSubmission {
    pub out_fence: Option<OwnedFd>,
    #[doc(hidden)]
    pub omitted_properties: u8,
}

impl AtomicDiscoveryRequest {
    pub const fn new(connector: ConnectorId, crtc: CrtcId, framebuffer_format: u32) -> Self {
        Self {
            connector,
            crtc,
            framebuffer_format,
        }
    }

    pub const fn connector(self) -> ConnectorId {
        self.connector
    }

    pub const fn crtc(self) -> CrtcId {
        self.crtc
    }

    pub const fn framebuffer_format(self) -> u32 {
        self.framebuffer_format
    }
}

pub fn discover_atomic_pipeline(
    fd: BorrowedFd<'_>,
    request: AtomicDiscoveryRequest,
) -> Result<AtomicDiscovery, AtomicKmsError> {
    enable_universal_planes_client_capability(fd)?;
    enable_atomic_client_capability(fd)?;
    AtomicDiscovery::discover(
        fd,
        request.connector,
        request.crtc,
        request.framebuffer_format,
    )
}

fn mode_matches(
    candidate: &drm_sys::drm_mode_modeinfo,
    expected: &drm_sys::drm_mode_modeinfo,
) -> bool {
    candidate.hdisplay == expected.hdisplay
        && candidate.vdisplay == expected.vdisplay
        && candidate.vrefresh == expected.vrefresh
}

impl AtomicDiscovery {
    pub fn discover(
        fd: BorrowedFd<'_>,
        connector: ConnectorId,
        crtc: CrtcId,
        framebuffer_format: u32,
    ) -> Result<Self, AtomicKmsError> {
        let connector_entries =
            object_properties(fd, connector.get(), drm_sys::DRM_MODE_OBJECT_CONNECTOR)?;
        let crtc_entries = object_properties(fd, crtc.get(), drm_sys::DRM_MODE_OBJECT_CRTC)?;
        let connector_props = AtomicConnectorProperties::discover(&connector_entries)?;
        let crtc_props = AtomicCrtcProperties::discover(&crtc_entries)?;

        let mut crtcs = Vec::new();
        drm_ffi::mode::get_resources(fd, None, Some(&mut crtcs), None, None).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingObject,
                format!("enumerate CRTCs for primary-plane selection failed: {error}"),
            )
        })?;
        let crtc_index = crtcs
            .iter()
            .position(|id| *id == crtc.get())
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingObject,
                    format!("selected CRTC {} is absent from DRM resources", crtc.get()),
                )
            })?;

        let mut plane_ids = Vec::new();
        drm_ffi::mode::get_plane_resources(fd, Some(&mut plane_ids)).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingObject,
                format!("enumerate DRM planes failed: {error}"),
            )
        })?;
        let mut candidates = Vec::new();
        let mut plane_property_entries = Vec::<(PlaneId, Vec<DrmProperty>)>::new();
        for raw_id in plane_ids {
            let Some(id) = PlaneId::new(raw_id) else {
                continue;
            };
            let mut formats = Vec::new();
            let plane =
                drm_ffi::mode::get_plane(fd, raw_id, Some(&mut formats)).map_err(|error| {
                    AtomicKmsError::new(
                        AtomicKmsErrorKind::MissingObject,
                        format!("query DRM plane {raw_id} failed: {error}"),
                    )
                })?;
            let entries = object_properties(fd, raw_id, drm_sys::DRM_MODE_OBJECT_PLANE)?;
            let plane_type = property_value(&entries, "type")
                .map(plane_type_from_value)
                .unwrap_or(PlaneType::Unknown(u64::MAX));
            candidates.push(PlaneCandidate {
                id,
                plane_type,
                possible_crtcs: plane.possible_crtcs,
                formats,
                current_crtc: CrtcId::new(plane.crtc_id),
            });
            plane_property_entries.push((id, entries));
        }
        let selected = select_primary_plane(&candidates, crtc_index, crtc, framebuffer_format)?;
        let selected_id = selected.id;
        let selected_possible_crtcs = selected.possible_crtcs;
        let selected_formats = selected.formats.clone();
        let cursor_selected = select_cursor_plane(
            &candidates,
            crtc_index,
            crtc,
            super::DRM_FORMAT_ARGB8888,
            selected_id,
        );
        let plane_entries = plane_property_entries
            .iter()
            .find(|(id, _)| *id == selected_id)
            .map(|(_, entries)| entries.clone())
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingObject,
                    "selected primary plane properties disappeared",
                )
            })?;
        let plane_props = AtomicPlaneProperties::discover(&plane_entries)?;
        let plane_scanout_formats = match property_value(&plane_entries, "IN_FORMATS") {
            Some(blob_id) if blob_id != 0 => {
                let blob_id = u32::try_from(blob_id).map_err(|_| {
                    AtomicKmsError::new(
                        AtomicKmsErrorKind::MalformedPropertyBlob,
                        "primary-plane IN_FORMATS blob ID exceeds u32",
                    )
                })?;
                parse_in_formats_blob(&property_blob(fd, blob_id)?)?
            }
            _ => Vec::new(),
        };
        let plane_async_scanout_formats = match property_value(&plane_entries, "IN_FORMATS_ASYNC") {
            Some(blob_id) => {
                let blob_id = u32::try_from(blob_id).map_err(|_| {
                    AtomicKmsError::new(
                        AtomicKmsErrorKind::MalformedPropertyBlob,
                        "primary-plane IN_FORMATS_ASYNC blob ID exceeds u32",
                    )
                })?;
                if blob_id == 0 {
                    return Err(AtomicKmsError::new(
                        AtomicKmsErrorKind::MalformedPropertyBlob,
                        "primary-plane IN_FORMATS_ASYNC blob ID is zero",
                    ));
                }
                parse_in_formats_blob(&property_blob(fd, blob_id)?)?
            }
            None => Vec::new(),
        };
        let cursor_plane = cursor_selected.and_then(|selected_cursor| {
            let entries = plane_property_entries
                .iter()
                .find(|(id, _)| *id == selected_cursor.id)
                .map(|(_, entries)| entries.clone())?;
            let property_ids = AtomicPlaneProperties::discover_cursor(&entries).ok()?;
            let property_set =
                PropertySet::new(DrmObjectKind::CursorPlane, entries.clone()).ok()?;
            let alpha_maximum = property_set.alpha_maximum();
            if property_set.contains("alpha") && alpha_maximum.is_none() {
                return None;
            }
            let pixel_blend_mode_premultiplied = match property_set.premultiplied_blend_value() {
                None => None,
                Some(Some(value)) => Some(value),
                Some(None) => return None,
            };
            let scanout_formats = match property_value(&entries, "IN_FORMATS") {
                Some(blob_id) if blob_id != 0 => {
                    let blob_id = u32::try_from(blob_id).ok()?;
                    parse_in_formats_blob(&property_blob(fd, blob_id).ok()?).ok()?
                }
                _ => Vec::new(),
            };
            let format_modifier =
                select_cursor_format_modifier(&scanout_formats, &selected_cursor.formats)?;
            Some(AtomicCursorPlaneProperties {
                plane_id: selected_cursor.id.get(),
                crtc_id: crtc.get(),
                fb_id: property_ids.fb_id.0.get(),
                crtc_x: property_ids.crtc_x.0.get(),
                crtc_y: property_ids.crtc_y.0.get(),
                crtc_w: property_ids.crtc_w.0.get(),
                crtc_h: property_ids.crtc_h.0.get(),
                src_x: property_ids.src_x.0.get(),
                src_y: property_ids.src_y.0.get(),
                src_w: property_ids.src_w.0.get(),
                src_h: property_ids.src_h.0.get(),
                in_formats: property_ids.in_formats.map(|id| id.0.get()),
                rotation: property_ids.rotation.map(|id| id.0.get()),
                property_ids,
                format_modifier,
                alpha_maximum,
                pixel_blend_mode_premultiplied,
            })
        });
        let cursor_snapshot = cursor_plane.as_ref().and_then(|cursor| {
            let entries = plane_property_entries
                .iter()
                .find(|(id, _)| *id == PlaneId::new(cursor.plane_id).unwrap())
                .map(|(_, entries)| entries)?;
            Some(AtomicCursorPlaneSnapshot {
                fb_id: required_value(entries, "FB_ID", DrmObjectKind::CursorPlane).ok()?,
                crtc_id: required_value(entries, "CRTC_ID", DrmObjectKind::CursorPlane).ok()?,
                src_x: required_value(entries, "SRC_X", DrmObjectKind::CursorPlane).ok()?,
                src_y: required_value(entries, "SRC_Y", DrmObjectKind::CursorPlane).ok()?,
                src_w: required_value(entries, "SRC_W", DrmObjectKind::CursorPlane).ok()?,
                src_h: required_value(entries, "SRC_H", DrmObjectKind::CursorPlane).ok()?,
                crtc_x: required_value(entries, "CRTC_X", DrmObjectKind::CursorPlane).ok()?,
                crtc_y: required_value(entries, "CRTC_Y", DrmObjectKind::CursorPlane).ok()?,
                crtc_w: required_value(entries, "CRTC_W", DrmObjectKind::CursorPlane).ok()?,
                crtc_h: required_value(entries, "CRTC_H", DrmObjectKind::CursorPlane).ok()?,
                alpha: property_value(entries, "alpha"),
                pixel_blend_mode: property_value(entries, "pixel blend mode"),
            })
        });
        let overlay_planes = select_overlay_planes(
            &candidates,
            crtc_index,
            crtc,
            selected_id,
            cursor_plane
                .as_ref()
                .and_then(|cursor| PlaneId::new(cursor.plane_id)),
        )
        .into_iter()
        .filter_map(|candidate| {
            // An overlay with unusable properties is skipped, never fatal:
            // the primary plane keeps working without it.
            let entries = plane_property_entries
                .iter()
                .find(|(id, _)| *id == candidate.id)
                .map(|(_, entries)| entries)?;
            let property_ids = AtomicPlaneProperties::discover_overlay(entries).ok()?;
            let property_set =
                PropertySet::new(DrmObjectKind::OverlayPlane, entries.clone()).ok()?;
            let alpha_maximum = property_set.alpha_maximum();
            if property_set.contains("alpha") && alpha_maximum.is_none() {
                return None;
            }
            let pixel_blend_mode_premultiplied = match property_set.premultiplied_blend_value() {
                None => None,
                Some(Some(value)) => Some(value),
                Some(None) => return None,
            };
            let scanout_formats = match property_value(entries, "IN_FORMATS") {
                Some(blob_id) if blob_id != 0 => {
                    let blob_id = u32::try_from(blob_id).ok()?;
                    parse_in_formats_blob(&property_blob(fd, blob_id).ok()?).ok()?
                }
                _ => Vec::new(),
            };
            Some(AtomicOverlayPlaneProperties {
                plane_id: candidate.id,
                property_ids,
                formats: candidate.formats.clone(),
                scanout_formats,
                alpha_maximum,
                pixel_blend_mode_premultiplied,
                zpos_value: property_value(entries, "zpos"),
            })
        })
        .collect::<Vec<_>>();
        let cursor_width = cursor_dimension_from_capability(
            drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_CURSOR_WIDTH))
                .ok()
                .map(|capability| capability.value),
        );
        let cursor_height = cursor_dimension_from_capability(
            drm_ffi::get_capability(fd, u64::from(drm_sys::DRM_CAP_CURSOR_HEIGHT))
                .ok()
                .map(|capability| capability.value),
        );
        let optional = AtomicOptionalCapabilities {
            vrr_enabled: crtc_props.vrr_enabled.is_some(),
            in_fence_fd: plane_props.in_fence_fd.is_some(),
            out_fence_ptr: crtc_props.out_fence_ptr.is_some(),
            framebuffer_damage_clips: plane_props.damage_clips.is_some(),
            async_page_flip: drm_ffi::get_capability(
                fd,
                u64::from(drm_sys::DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP),
            )
            .ok()
            .is_some_and(|capability| capability.value != 0),
        };
        let snapshot = AtomicPipelineSnapshot {
            connector_crtc_id: required_value(
                &connector_entries,
                "CRTC_ID",
                DrmObjectKind::Connector,
            )?,
            connector_content_type: connector_props.content_type_value,
            crtc_active: required_value(&crtc_entries, "ACTIVE", DrmObjectKind::Crtc)?,
            crtc_mode_id: required_value(&crtc_entries, "MODE_ID", DrmObjectKind::Crtc)?,
            crtc_vrr_enabled: property_value(&crtc_entries, "VRR_ENABLED"),
            plane_fb_id: required_value(&plane_entries, "FB_ID", DrmObjectKind::PrimaryPlane)?,
            plane_crtc_id: required_value(&plane_entries, "CRTC_ID", DrmObjectKind::PrimaryPlane)?,
            src_x: required_value(&plane_entries, "SRC_X", DrmObjectKind::PrimaryPlane)?,
            src_y: required_value(&plane_entries, "SRC_Y", DrmObjectKind::PrimaryPlane)?,
            src_w: required_value(&plane_entries, "SRC_W", DrmObjectKind::PrimaryPlane)?,
            src_h: required_value(&plane_entries, "SRC_H", DrmObjectKind::PrimaryPlane)?,
            crtc_x: required_value(&plane_entries, "CRTC_X", DrmObjectKind::PrimaryPlane)?,
            crtc_y: required_value(&plane_entries, "CRTC_Y", DrmObjectKind::PrimaryPlane)?,
            crtc_w: required_value(&plane_entries, "CRTC_W", DrmObjectKind::PrimaryPlane)?,
            crtc_h: required_value(&plane_entries, "CRTC_H", DrmObjectKind::PrimaryPlane)?,
            cursor: cursor_snapshot,
        };
        Ok(Self {
            pipeline: AtomicPipelineProperties {
                connector,
                crtc,
                plane: selected_id,
                connector_props,
                crtc_props,
                plane_props,
                cursor_plane: cursor_plane.clone(),
                overlay_planes,
                primary_scaling: None,
            },
            snapshot,
            optional,
            framebuffer_format,
            plane_possible_crtcs: selected_possible_crtcs,
            plane_formats: selected_formats,
            plane_scanout_formats,
            plane_async_scanout_formats,
            cursor_plane,
            cursor_width,
            cursor_height,
        })
    }

    fn validate_live_pipeline(
        &self,
        fd: BorrowedFd<'_>,
        expected_mode: &drm_sys::drm_mode_modeinfo,
    ) -> Result<(), AtomicKmsError> {
        let mut crtcs = Vec::new();
        let mut connectors = Vec::new();
        drm_ffi::mode::get_resources(fd, None, Some(&mut crtcs), Some(&mut connectors), None)
            .map_err(|error| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::DeviceLost,
                    format!("revalidate DRM resources before session recovery failed: {error}"),
                )
            })?;
        if !crtcs.contains(&self.pipeline.crtc.get()) {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!(
                    "recovery CRTC {} is no longer present",
                    self.pipeline.crtc.get()
                ),
            ));
        }
        if !connectors.contains(&self.pipeline.connector.get()) {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!(
                    "recovery connector {} is no longer present",
                    self.pipeline.connector.get()
                ),
            ));
        }

        let mut modes = Vec::new();
        let connector = drm_ffi::mode::get_connector(
            fd,
            self.pipeline.connector.get(),
            None,
            None,
            Some(&mut modes),
            None,
            true,
        )
        .map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!("revalidate connector mode before session recovery failed: {error}"),
            )
        })?;
        if connector.connection != 1 || !modes.iter().any(|mode| mode_matches(mode, expected_mode))
        {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!(
                    "recovery connector {} no longer exposes the selected mode",
                    self.pipeline.connector.get()
                ),
            ));
        }

        let mut planes = Vec::new();
        drm_ffi::mode::get_plane_resources(fd, Some(&mut planes)).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!("revalidate DRM planes before session recovery failed: {error}"),
            )
        })?;
        if !planes.contains(&self.pipeline.plane.get()) {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!(
                    "recovery primary plane {} is no longer present",
                    self.pipeline.plane.get()
                ),
            ));
        }
        if let Some(cursor) = self.cursor_plane.as_ref()
            && !planes.contains(&cursor.plane_id)
        {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                format!(
                    "recovery cursor plane {} is no longer present",
                    cursor.plane_id
                ),
            ));
        }

        let connector_properties = object_properties(
            fd,
            self.pipeline.connector.get(),
            drm_sys::DRM_MODE_OBJECT_CONNECTOR,
        )?;
        AtomicConnectorProperties::discover(&connector_properties)?;
        let crtc_properties =
            object_properties(fd, self.pipeline.crtc.get(), drm_sys::DRM_MODE_OBJECT_CRTC)?;
        AtomicCrtcProperties::discover(&crtc_properties)?;
        let plane_properties = object_properties(
            fd,
            self.pipeline.plane.get(),
            drm_sys::DRM_MODE_OBJECT_PLANE,
        )?;
        AtomicPlaneProperties::discover(&plane_properties)?;
        if let Some(cursor) = self.cursor_plane.as_ref() {
            let cursor_properties =
                object_properties(fd, cursor.plane_id, drm_sys::DRM_MODE_OBJECT_PLANE)?;
            AtomicPlaneProperties::discover_cursor(&cursor_properties)?;
        }
        Ok(())
    }
}

fn property_value(properties: &[DrmProperty], name: &str) -> Option<u64> {
    properties
        .iter()
        .find(|property| property.name() == name)
        .map(|property| property.value)
}

fn required_value(
    properties: &[DrmProperty],
    name: &str,
    kind: DrmObjectKind,
) -> Result<u64, AtomicKmsError> {
    property_value(properties, name).ok_or_else(|| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::MissingProperty,
            format!("{kind:?} is missing property value {name}"),
        )
    })
}

#[derive(Debug)]
pub struct DrmAtomicBackend {
    fd: RawFd,
    discovery: AtomicDiscovery,
    mode_blob: ModeBlob<DrmModeBlobIo>,
    mode: Box<drm_sys::drm_mode_modeinfo>,
    geometry: AtomicPlaneGeometry,
    initial_property_count: usize,
    test_only_us: u64,
    initial_commit_us: u64,
    restored: bool,
    restore_on_drop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AtomicModesetPipelineIdentity {
    connector: ConnectorId,
    crtc: CrtcId,
    primary_plane: PlaneId,
}

/// A single validated runtime modeset request. TEST_ONLY and the real commit
/// clone this stored request, so candidate geometry and framebuffer selection
/// cannot drift between the two submissions.
#[derive(Debug)]
pub struct PreparedAtomicRuntimeModeset<I: ModeBlobIo> {
    mode_blob: ModeBlob<I>,
    mode: Box<drm_sys::drm_mode_modeinfo>,
    geometry: AtomicPlaneGeometry,
    #[cfg(test)]
    framebuffer: FramebufferId,
    #[cfg(test)]
    cursor: Option<AtomicCursorVisualState>,
    pipeline: AtomicModesetPipelineIdentity,
    request: AtomicRequest,
    tested: bool,
    committed: bool,
}

#[derive(Debug)]
pub(crate) struct ActiveAtomicRuntimeMode<I: ModeBlobIo> {
    mode_blob: ModeBlob<I>,
    mode: Box<drm_sys::drm_mode_modeinfo>,
    geometry: AtomicPlaneGeometry,
}

impl<I: ModeBlobIo> ActiveAtomicRuntimeMode<I> {
    #[cfg(test)]
    pub(crate) fn mode_blob_id(&self) -> BlobId {
        self.mode_blob.id()
    }

    #[cfg(test)]
    pub(crate) fn mode(&self) -> &drm_sys::drm_mode_modeinfo {
        &self.mode
    }

    #[cfg(test)]
    pub(crate) fn geometry(&self) -> AtomicPlaneGeometry {
        self.geometry
    }
}

impl<I: ModeBlobIo> PreparedAtomicRuntimeModeset<I> {
    pub(crate) fn prepare(
        io: I,
        pipeline: &AtomicPipelineProperties,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        // Runtime modesets keep the session's primary scaling: they only
        // change the mode under an unchanged composed-frame scaling (none).
        if width == 0
            || height == 0
            || pipeline.primary_scaling.is_some()
            || u32::from(mode.hdisplay) != width
            || u32::from(mode.vdisplay) != height
        {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::InvalidGeometry,
                "runtime Atomic modeset dimensions do not match the exact DRM mode",
            ));
        }
        let mode_blob = ModeBlob::create(io, &mode)?;
        let geometry = AtomicPlaneGeometry::fullscreen(width, height)?;
        let mut request = AtomicRequest::initial_modeset_for_pipeline(
            pipeline,
            mode_blob.id(),
            framebuffer,
            geometry,
            cursor.as_ref(),
        )?;
        request.set_managed_crtc_ctm(pipeline)?;
        request.set_connector_content_type(pipeline, DrmContentType::Graphics.as_str())?;
        Ok(Self {
            mode_blob,
            mode: Box::new(mode),
            geometry,
            #[cfg(test)]
            framebuffer,
            #[cfg(test)]
            cursor,
            pipeline: AtomicModesetPipelineIdentity {
                connector: pipeline.connector,
                crtc: pipeline.crtc,
                primary_plane: pipeline.plane,
            },
            request,
            tested: false,
            committed: false,
        })
    }

    pub(crate) fn test_only_with(
        &mut self,
        mut submit: impl FnMut(&AtomicSubmission) -> Result<(), AtomicKmsError>,
        pipeline: &AtomicPipelineProperties,
    ) -> Result<(), AtomicKmsError> {
        self.ensure_pipeline(pipeline)?;
        let mut request = self.request.clone();
        request.set_test_input_fence_none(pipeline)?;
        let submission = AtomicSubmission {
            request,
            flags: AtomicCommitFlags::test_only_allow_modeset(),
            user_data: 0,
        };
        submit(&submission).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::TestOnlyRejected,
                format!("runtime atomic TEST_ONLY modeset rejected: {error}"),
            )
        })?;
        self.tested = true;
        Ok(())
    }

    pub(crate) fn commit_with(
        &mut self,
        mut submit: impl FnMut(&AtomicSubmission) -> Result<(), AtomicKmsError>,
        pipeline: &AtomicPipelineProperties,
    ) -> Result<(), AtomicKmsError> {
        self.ensure_pipeline(pipeline)?;
        if !self.tested {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "runtime Atomic modeset candidate must pass TEST_ONLY before commit",
            ));
        }
        let submission = AtomicSubmission {
            request: self.request.clone(),
            flags: AtomicCommitFlags::allow_modeset(),
            user_data: 0,
        };
        submit(&submission).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::InitialCommitRejected,
                format!("runtime atomic modeset commit rejected: {error}"),
            )
        })?;
        self.committed = true;
        Ok(())
    }

    fn ensure_pipeline(&self, pipeline: &AtomicPipelineProperties) -> Result<(), AtomicKmsError> {
        let matches = self.pipeline
            == (AtomicModesetPipelineIdentity {
                connector: pipeline.connector,
                crtc: pipeline.crtc,
                primary_plane: pipeline.plane,
            });
        if matches {
            Ok(())
        } else {
            Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                "runtime Atomic modeset candidate pipeline identity changed",
            ))
        }
    }

    pub(crate) fn adopt(self) -> Result<ActiveAtomicRuntimeMode<I>, AtomicKmsError> {
        if !self.committed {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "runtime Atomic mode cannot be adopted before real commit",
            ));
        }
        Ok(ActiveAtomicRuntimeMode {
            mode_blob: self.mode_blob,
            mode: self.mode,
            geometry: self.geometry,
        })
    }

    /// Consumes a candidate immediately after its successful real commit.
    /// `commit_with` is the only operation that sets `committed`; the runtime
    /// calls this on the same event-loop turn, with no fallible work in between.
    pub(crate) fn adopt_committed(self) -> ActiveAtomicRuntimeMode<I> {
        debug_assert!(self.committed, "only a committed modeset may be adopted");
        ActiveAtomicRuntimeMode {
            mode_blob: self.mode_blob,
            mode: self.mode,
            geometry: self.geometry,
        }
    }

    #[cfg(test)]
    pub(crate) fn request(&self) -> &AtomicRequest {
        &self.request
    }

    #[cfg(test)]
    pub(crate) fn candidate_parts(
        &self,
    ) -> (
        BlobId,
        drm_sys::drm_mode_modeinfo,
        AtomicPlaneGeometry,
        FramebufferId,
        Option<AtomicCursorVisualState>,
    ) {
        (
            self.mode_blob.id(),
            *self.mode,
            self.geometry,
            self.framebuffer,
            self.cursor,
        )
    }
}

fn append_candidate_ctm(
    request: &mut AtomicRequest,
    pipeline: &AtomicPipelineProperties,
    ctm: Option<Option<BlobId>>,
) -> Result<(), AtomicKmsError> {
    if let Some(blob) = ctm {
        let property = pipeline.crtc_props.ctm.ok_or_else(|| AtomicKmsError::new(
            AtomicKmsErrorKind::TestOnlyRejected, "CRTC CTM unavailable"))?;
        request.set_crtc(pipeline.crtc, property, blob.map_or(0, |id| u64::from(id.get())))?;
    }
    Ok(())
}

impl DrmAtomicBackend {
    pub fn commit_submitter(&self) -> AtomicCommitSubmitter {
        AtomicCommitSubmitter::new(self.fd, self.discovery.pipeline.clone())
    }

    /// Whether this CRTC exposes the color transformation matrix.
    pub fn supports_crtc_ctm(&self) -> bool {
        self.discovery.pipeline.crtc_props.ctm.is_some()
    }

    /// Create a `drm_color_ctm` property blob (row-major S31.32 values).
    pub fn create_ctm_blob(&self, matrix: &[u64; 9]) -> Result<BlobId, AtomicKmsError> {
        let mut bytes = [0u8; 72];
        for (chunk, value) in bytes.chunks_exact_mut(8).zip(matrix) {
            chunk.copy_from_slice(&value.to_ne_bytes());
        }
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        let blob = drm_ffi::mode::create_property_blob(fd, &mut bytes).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::BlobCreation,
                format!("create CTM blob: {error}"),
            )
        })?;
        BlobId::new(blob.blob_id).ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::BlobCreation,
                "DRM returned CTM blob ID zero",
            )
        })
    }

    /// Commit only the managed CRTC CTM (blocking, no page-flip event). Used
    /// when no presentation is queued or in flight: an idle desktop produces
    /// no frames, so the transform would otherwise wait for the next repaint.
    /// Returns false when there is no managed CTM or no CTM property.
    pub fn commit_managed_crtc_ctm(&self) -> Result<bool, AtomicKmsError> {
        let mut request = AtomicRequest::new();
        if !request.set_managed_crtc_ctm(&self.discovery.pipeline)? {
            return Ok(false);
        }
        let submission = AtomicSubmission {
            request,
            flags: AtomicCommitFlags::blocking_update(),
            user_data: 0,
        };
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &submission,
            AtomicKmsErrorKind::FlipRejected,
            "atomic CRTC color transform update",
        )?;
        Ok(true)
    }

    /// Validate and commit a candidate without publishing it to presentation.
    /// Caller owns the idle submission boundary and the candidate blob.
    pub fn commit_candidate_crtc_ctm(&self, blob: Option<BlobId>) -> Result<(), AtomicKmsError> {
        let pipeline = &self.discovery.pipeline;
        let property = pipeline.crtc_props.ctm.ok_or_else(|| AtomicKmsError::new(
            AtomicKmsErrorKind::TestOnlyRejected, "CRTC CTM unavailable"))?;
        let mut request = AtomicRequest::new();
        request.set_crtc(pipeline.crtc, property, blob.map_or(0, |id| u64::from(id.get())))?;
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(fd, &AtomicSubmission::test_only(request.clone()),
            AtomicKmsErrorKind::TestOnlyRejected, "candidate CTM TEST_ONLY")?;
        submit_atomic(fd, &AtomicSubmission {
            request, flags: AtomicCommitFlags::blocking_update(), user_data: 0,
        }, AtomicKmsErrorKind::FlipRejected, "candidate CTM blocking commit")
    }

    /// Drop the compositor's handle; committed state keeps its own reference.
    pub fn destroy_property_blob(&self, blob: BlobId) {
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        let _ = drm_ffi::mode::destroy_property_blob(fd, blob.get());
    }

    pub fn prepare_runtime_modeset_candidate(
        &self,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<AtomicCursorVisualState>,
    ) -> Result<PreparedAtomicRuntimeModeset<DrmModeBlobIo>, AtomicKmsError> {
        PreparedAtomicRuntimeModeset::prepare(
            DrmModeBlobIo::new(self.fd),
            &self.discovery.pipeline,
            mode,
            width,
            height,
            framebuffer,
            cursor,
        )
    }

    pub fn test_runtime_modeset_candidate(
        &self,
        candidate: &mut PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        candidate.test_only_with(
            |submission| {
                submit_atomic(
                    fd,
                    submission,
                    AtomicKmsErrorKind::TestOnlyRejected,
                    "runtime atomic TEST_ONLY modeset",
                )
            },
            &self.discovery.pipeline,
        )
    }

    pub fn commit_runtime_modeset_candidate(
        &self,
        candidate: &mut PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        candidate.commit_with(
            |submission| {
                submit_atomic(
                    fd,
                    submission,
                    AtomicKmsErrorKind::InitialCommitRejected,
                    "runtime atomic modeset commit",
                )
            },
            &self.discovery.pipeline,
        )
    }

    pub fn adopt_runtime_modeset_candidate(
        &mut self,
        candidate: PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        candidate.ensure_pipeline(&self.discovery.pipeline)?;
        let assignment_count = candidate.request.assignment_count();
        let active = candidate.adopt()?;
        self.mode_blob = active.mode_blob;
        self.mode = active.mode;
        self.geometry = active.geometry;
        self.initial_property_count = assignment_count;
        Ok(())
    }

    /// Finalizes the runtime pipeline after the kernel accepted the exact
    /// candidate request previously tested against this pipeline.
    pub fn adopt_committed_runtime_modeset_candidate(
        &mut self,
        candidate: PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) {
        let assignment_count = candidate.request.assignment_count();
        let active = candidate.adopt_committed();
        self.mode_blob = active.mode_blob;
        self.mode = active.mode;
        self.geometry = active.geometry;
        self.initial_property_count = assignment_count;
    }

    pub fn test_initial_from_discovery(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
    ) -> Result<(), AtomicKmsError> {
        Self::test_initial_from_discovery_with_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            None,
        )
    }

    pub fn test_initial_from_discovery_with_cursor(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        let mut pipeline = discovery.pipeline.clone();
        pipeline.primary_scaling = primary_scaling_for_mode(width, height, &mode);
        let mode_blob = ModeBlob::create(DrmModeBlobIo::new(fd.as_raw_fd()), &mode)?;
        let geometry = AtomicPlaneGeometry::for_mode(width, height, &mode)?;
        let mut request = AtomicRequest::initial_modeset_for_pipeline(
            &pipeline,
            mode_blob.id(),
            framebuffer,
            geometry,
            cursor,
        )?;
        request.set_managed_crtc_ctm(&pipeline)?;
        request.set_test_input_fence_none(&discovery.pipeline)?;
        submit_atomic(
            fd,
            &AtomicSubmission {
                request,
                flags: AtomicCommitFlags::initial_test(),
                user_data: 0,
            },
            AtomicKmsErrorKind::TestOnlyRejected,
            "pre-render atomic TEST_ONLY commit",
        )
    }

    /// TEST_ONLY the initial modeset with the first overlay plane showing
    /// `overlay_framebuffer` at `overlay_geometry`, on top of the primary
    /// plane. Never commits; used to learn whether the hardware accepts a
    /// primary + overlay (+ cursor) combination. Errors with
    /// `MissingObject` when the pipeline has no overlay plane.
    #[allow(clippy::too_many_arguments)]
    pub fn test_initial_with_overlay_from_discovery(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
        overlay_framebuffer: FramebufferId,
        overlay_geometry: AtomicPlaneGeometry,
    ) -> Result<(), AtomicKmsError> {
        let overlay = discovery.pipeline.overlay_planes.first().ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingObject,
                "pipeline has no overlay plane",
            )
        })?;
        let mut pipeline = discovery.pipeline.clone();
        pipeline.primary_scaling = primary_scaling_for_mode(width, height, &mode);
        let mode_blob = ModeBlob::create(DrmModeBlobIo::new(fd.as_raw_fd()), &mode)?;
        let geometry = AtomicPlaneGeometry::for_mode(width, height, &mode)?;
        let mut request = AtomicRequest::initial_modeset_for_pipeline(
            &pipeline,
            mode_blob.id(),
            framebuffer,
            geometry,
            cursor,
        )?;
        request.set_test_input_fence_none(&discovery.pipeline)?;
        request.append_overlay_plane(
            pipeline.crtc,
            overlay,
            overlay_framebuffer,
            overlay_geometry,
            None,
        )?;
        submit_atomic(
            fd,
            &AtomicSubmission {
                request,
                flags: AtomicCommitFlags::initial_test(),
                user_data: 0,
            },
            AtomicKmsErrorKind::TestOnlyRejected,
            "overlay plane atomic TEST_ONLY commit",
        )
    }

    pub fn initialize_from_discovery(
        fd: BorrowedFd<'_>,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
    ) -> Result<Self, AtomicKmsError> {
        Self::initialize_from_discovery_with_fence(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            None,
        )
    }

    pub fn initialize_from_discovery_with_cursor(
        fd: BorrowedFd<'_>,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        Self::initialize_from_discovery_with_fence_and_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            None,
            cursor,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_from_discovery_with_fence(
        fd: BorrowedFd<'_>,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        initial_in_fence: Option<OwnedFd>,
    ) -> Result<Self, AtomicKmsError> {
        Self::initialize_from_discovery_with_fence_and_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            initial_in_fence,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_from_discovery_with_fence_and_cursor(
        fd: BorrowedFd<'_>,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        initial_in_fence: Option<OwnedFd>,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let mut discovery = discovery;
        discovery.pipeline.primary_scaling = primary_scaling_for_mode(width, height, &mode);
        let mode_blob = ModeBlob::create(DrmModeBlobIo::new(fd.as_raw_fd()), &mode)?;
        let geometry = AtomicPlaneGeometry::for_mode(width, height, &mode)?;
        // Prefer a non-modesetting atomic update during a native login
        // handoff, but only for an identical, currently active pipeline.
        // The kernel's TEST_ONLY check is the final authority.
        let handoff_requested=std::env::var_os("ASTREA_SESSION_HANDOFF").as_deref()==Some(std::ffi::OsStr::new("1"));
        let active_mode_blob = handoff_requested.then(|| {
            u32::try_from(discovery.snapshot.crtc_mode_id).ok()
                .and_then(BlobId::new)
                .and_then(|id| property_blob(fd, id.get()).ok()
                    .and_then(|bytes| handoff_mode_from_blob(&bytes))
                    .map(|live| (id, live)))
        }).flatten();
        let active_mode_matches = active_mode_blob.as_ref()
            .is_some_and(|(_, live)| same_handoff_timing(live, &mode));
        if handoff_requested {
            eprintln!("astrea-handoff event=active_mode_validation attempt={} mode_blob={} mode_match={} requested={:?} active_mode={:?}",
                std::env::var("ASTREA_HANDOFF_ID").unwrap_or_default(),
                discovery.snapshot.crtc_mode_id, active_mode_matches, mode,
                active_mode_blob.as_ref().map(|(_, live)| live));
        }
        if handoff_requested
            && discovery.snapshot.crtc_active==1
            && discovery.snapshot.connector_crtc_id==u64::from(discovery.pipeline.crtc.get())
            && discovery.snapshot.plane_crtc_id==u64::from(discovery.pipeline.crtc.get())
            && discovery.snapshot.plane_fb_id!=0
            && active_mode_matches
        {
            if let Some((active_blob, _)) = active_mode_blob
            {
                let attempt=(|| -> Result<(usize,u64,u64),AtomicKmsError>{
                    let mut request=initial_modeset_request_from_discovery_with_cursor(
                        &discovery,active_blob,framebuffer,geometry,cursor)?;
                    let mut test_request=request.clone();
                    test_request.set_test_input_fence_none(&discovery.pipeline)?;
                    let test_started=Instant::now();
                    submit_atomic(fd,&AtomicSubmission::test_only(test_request),AtomicKmsErrorKind::TestOnlyRejected,"handoff initial no-modeset test")?;
                    let test_us=super::submission::elapsed_micros(test_started);
                    let property_count=request.assignment_count();
                    if let Some(fence)=initial_in_fence.as_ref(){
                        request.set_initial_input_fence(&discovery.pipeline,fence.as_raw_fd())?;
                    }
                    let started=Instant::now();
                    submit_atomic(fd,&AtomicSubmission{request,flags:AtomicCommitFlags::blocking_update(),user_data:0},AtomicKmsErrorKind::InitialCommitRejected,"handoff initial no-modeset commit")?;
                    Ok((property_count,test_us,super::submission::elapsed_micros(started)))
                })();
                match attempt{
                    Ok((initial_property_count,test_only_us,initial_commit_us))=>{
                        eprintln!("astrea-handoff event=initial_commit_no_modeset attempt={}",std::env::var("ASTREA_HANDOFF_ID").unwrap_or_default());
                        return Ok(Self{fd:fd.as_raw_fd(),discovery,mode_blob,mode:Box::new(mode),geometry,
                            initial_property_count,test_only_us,initial_commit_us,restored:false,restore_on_drop:true});
                    }
                    Err(error)=>eprintln!("astrea-handoff event=initial_modeset_fallback attempt={} error={error}",std::env::var("ASTREA_HANDOFF_ID").unwrap_or_default()),
                }
            }
        }
        if handoff_requested {
            eprintln!("astrea-handoff event=initial_full_modeset attempt={} active={} connector_crtc={} plane_crtc={} previous_fb={}",
                std::env::var("ASTREA_HANDOFF_ID").unwrap_or_default(),discovery.snapshot.crtc_active,discovery.snapshot.connector_crtc_id,
                discovery.snapshot.plane_crtc_id,discovery.snapshot.plane_fb_id);
        }
        let mut request = initial_modeset_request_from_discovery_with_cursor(
            &discovery,
            mode_blob.id(),
            framebuffer,
            geometry,
            cursor,
        )?;
        let mut test_request = request.clone();
        test_request.set_test_input_fence_none(&discovery.pipeline)?;
        let test = AtomicSubmission {
            request: test_request,
            flags: AtomicCommitFlags::initial_test(),
            user_data: 0,
        };
        let test_started = Instant::now();
        submit_atomic(
            fd,
            &test,
            AtomicKmsErrorKind::TestOnlyRejected,
            "initial atomic TEST_ONLY commit",
        )?;
        let test_only_us = super::submission::elapsed_micros(test_started);
        let initial_property_count = request.assignment_count();
        if let Some(in_fence) = initial_in_fence.as_ref() {
            request.set_initial_input_fence(&discovery.pipeline, in_fence.as_raw_fd())?;
        }
        let real = AtomicSubmission {
            request,
            flags: AtomicCommitFlags::initial_real(),
            user_data: 0,
        };
        // Observe, rather than wait on, the initial fence. This distinguishes
        // GPU readiness from time spent inside the driver's blocking modeset.
        // The fence and CTM ownership remain unchanged.
        let fence_readiness = || {
            initial_in_fence.as_ref().map(|fence| {
                crate::native::sync_file::probe_fence_readiness(std::os::fd::AsFd::as_fd(fence))
            })
        };
        eprintln!(
            "typhon kms: event=initial_modeset_begin connector={} crtc={} flags={:#x} properties={} test_us={} managed_ctm={:?} fence={:?}",
            discovery.pipeline.connector.get(),
            discovery.pipeline.crtc.get(),
            real.flags.bits(),
            initial_property_count,
            test_only_us,
            super::color::managed_crtc_ctm(),
            fence_readiness(),
        );
        let initial_commit_started = Instant::now();
        let result = submit_atomic(
            fd,
            &real,
            AtomicKmsErrorKind::InitialCommitRejected,
            "initial atomic modeset commit",
        );
        let initial_commit_us = super::submission::elapsed_micros(initial_commit_started);
        eprintln!(
            "typhon kms: event=initial_modeset_end commit_us={} success={} fence={:?}",
            initial_commit_us,
            result.is_ok(),
            fence_readiness(),
        );
        if let Err(error) = result {
            rollback_pipeline(fd, &discovery);
            return Err(error);
        }
        Ok(Self {
            fd: fd.as_raw_fd(),
            discovery,
            mode_blob,
            mode: Box::new(mode),
            geometry,
            initial_property_count,
            test_only_us,
            initial_commit_us,
            restored: false,
            restore_on_drop: true,
        })
    }

    pub fn submit_flip_with_cursor(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        let mut request =
            AtomicRequest::primary_flip_with_cursor(&self.discovery.pipeline, framebuffer, cursor)?;
        request.set_presentation_state(
            &self.discovery.pipeline,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
        )?;
        let submission = AtomicSubmission::page_flip(request, token);
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &submission,
            AtomicKmsErrorKind::FlipRejected,
            "atomic primary-plane flip",
        )
    }

    pub fn submit_cursor_flip(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        token: PageFlipToken,
    ) -> Result<(), AtomicKmsError> {
        let mut request = AtomicRequest::cursor_only(&self.discovery.pipeline, cursor)?;
        request.set_presentation_state(
            &self.discovery.pipeline,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
        )?;
        let submission = AtomicSubmission::page_flip(request, token);
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &submission,
            AtomicKmsErrorKind::FlipRejected,
            "atomic cursor-plane update",
        )
    }

    pub fn test_atomic_cursor_flip(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        let mut request = AtomicRequest::cursor_only(&self.discovery.pipeline, cursor)?;
        request.set_presentation_state(
            &self.discovery.pipeline,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
        )?;
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &AtomicSubmission::test_only(request),
            AtomicKmsErrorKind::TestOnlyRejected,
            "atomic cursor-plane TEST_ONLY update",
        )
    }

    pub fn submit_atomic_flip(
        &self,
        request: AtomicFlipRequest,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        super::submission::submit_atomic_flip_with(
            &self.discovery.pipeline,
            request,
            |submission| {
                submit_atomic(
                    fd,
                    submission,
                    AtomicKmsErrorKind::FlipRejected,
                    "atomic primary-plane flip with explicit fence",
                )
            },
        )
    }

    /// Change CRTC ACTIVE only: retain mode, connector and all framebuffer owners.
    /// TEST_ONLY is mandatory; reject rather than falling back to an unsafe partial commit.
    pub fn set_display_power(&self,enabled:bool)->Result<(),AtomicKmsError>{
        self.set_display_power_with_ctm(enabled, None)
    }

    /// Outer None preserves the existing CTM, Some(None) explicitly clears it.
    pub fn set_display_power_with_ctm(&self,enabled:bool,ctm:Option<Option<BlobId>>)->Result<(),AtomicKmsError>{
        let fd=unsafe{BorrowedFd::borrow_raw(self.fd)};
        let pipeline=&self.discovery.pipeline;
        let mut request=AtomicRequest::new();
        request.set_crtc(pipeline.crtc,pipeline.crtc_props.active,u64::from(enabled))?;
        append_candidate_ctm(&mut request,pipeline,ctm)?;
        submit_atomic(fd,&AtomicSubmission{request:request.clone(),flags:AtomicCommitFlags::initial_test(),user_data:0},
            AtomicKmsErrorKind::TestOnlyRejected,"DPMS ACTIVE test")?;
        submit_atomic(fd,&AtomicSubmission{request,flags:AtomicCommitFlags::initial_real(),user_data:0},
            AtomicKmsErrorKind::InitialCommitRejected,"DPMS ACTIVE commit")
    }

    /// Reassert the known connector/mode when ACTIVE-only wake was rejected.
    /// Does not replace or release any framebuffer or cursor owner.
    pub fn recover_display_power(&self)->Result<(),AtomicKmsError>{
        self.recover_display_power_with_ctm(None)
    }

    pub fn recover_display_power_with_ctm(&self,ctm:Option<Option<BlobId>>)->Result<(),AtomicKmsError>{
        let fd=unsafe{BorrowedFd::borrow_raw(self.fd)};
        let pipeline=&self.discovery.pipeline;
        self.discovery.validate_live_pipeline(fd,&self.mode)?;
        let mut request=AtomicRequest::new();
        request.set_connector(pipeline.connector,pipeline.connector_props.crtc_id,u64::from(pipeline.crtc.get()))?;
        request.set_crtc(pipeline.crtc,pipeline.crtc_props.mode_id,u64::from(self.mode_blob.id().get()))?;
        request.set_crtc(pipeline.crtc,pipeline.crtc_props.active,1)?;
        append_candidate_ctm(&mut request,pipeline,ctm)?;
        submit_atomic(fd,&AtomicSubmission{request:request.clone(),flags:AtomicCommitFlags::initial_test(),user_data:0},
            AtomicKmsErrorKind::TestOnlyRejected,"DPMS mode recovery test")?;
        submit_atomic(fd,&AtomicSubmission{request,flags:AtomicCommitFlags::initial_real(),user_data:0},
            AtomicKmsErrorKind::InitialCommitRejected,"DPMS mode recovery commit")
    }

    /// A blocking primary-plane update that may not modeset.
    /// Detach auxiliary planes before relinquishing the greeter.
    pub fn commit_handoff_black(&self,framebuffer:FramebufferId)->Result<(),AtomicKmsError>{
        let fd=unsafe{BorrowedFd::borrow_raw(self.fd)};
        let pipeline=&self.discovery.pipeline;
        let mut request=AtomicRequest::primary_flip_with_geometry(pipeline,framebuffer,self.geometry)?;
        super::append_cursor_plane_state(&mut request,pipeline,None)?;
        for overlay in &pipeline.overlay_planes{request.append_overlay_disable(overlay)?;}
        submit_atomic(fd,&AtomicSubmission::test_only(request.clone()),AtomicKmsErrorKind::InitialCommitRejected,"handoff black test")?;
        let submission=AtomicSubmission{request,flags:AtomicCommitFlags::blocking_update(),user_data:0};
        submit_atomic(fd,&submission,AtomicKmsErrorKind::InitialCommitRejected,"handoff black blocking commit")
    }

    pub fn recover(&self, framebuffer: FramebufferId) -> Result<(), AtomicKmsError> {
        self.recover_with_cursor(framebuffer, None)
    }

    pub fn recover_with_cursor(
        &self,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        self.recover_with_cursor_and_ctm(framebuffer, cursor, None)
    }

    pub fn recover_with_cursor_and_ctm(
        &self,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
        ctm: Option<Option<BlobId>>,
    ) -> Result<(), AtomicKmsError> {
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        self.discovery.validate_live_pipeline(fd, &self.mode)?;
        let pipeline = &self.discovery.pipeline;
        let mut request = AtomicRequest::resume_modeset_for_pipeline(
            pipeline,
            self.mode_blob.id(),
            framebuffer,
            self.geometry,
            cursor,
        )?;
        if ctm.is_some() {
            append_candidate_ctm(&mut request,pipeline,ctm)?;
            submit_atomic(fd,&AtomicSubmission{
                request:request.clone(), flags:AtomicCommitFlags::initial_test(), user_data:0,
            },AtomicKmsErrorKind::TestOnlyRejected,"session recovery CTM test")?;
        } else {
            request.set_managed_crtc_ctm(pipeline)?;
        }
        let submission = AtomicSubmission::resume_modeset(request);
        submit_atomic(
            fd,
            &submission,
            AtomicKmsErrorKind::InitialCommitRejected,
            "atomic native-session recovery modeset",
        )
    }

    pub fn rediscover_pipeline_for_recovery(
        &mut self,
        fd: BorrowedFd<'_>,
    ) -> Result<(), AtomicKmsError> {
        let request = AtomicDiscoveryRequest::new(
            self.discovery.pipeline.connector,
            self.discovery.pipeline.crtc,
            self.discovery.framebuffer_format,
        );
        let refreshed = discover_atomic_pipeline(fd, request)?;
        if refreshed.pipeline.plane != self.discovery.pipeline.plane
            || refreshed.pipeline.connector != self.discovery.pipeline.connector
            || refreshed.pipeline.crtc != self.discovery.pipeline.crtc
        {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::DeviceLost,
                "Atomic recovery rediscovered a different output pipeline",
            ));
        }
        self.discovery.refresh_live_pipeline_state(&refreshed);
        Ok(())
    }

    pub fn disarm_drm_io(&mut self) {
        self.restore_on_drop = false;
        self.restored = true;
        self.mode_blob.disarm();
    }

    pub const fn discovery(&self) -> &AtomicDiscovery {
        &self.discovery
    }

    pub fn restore(&mut self) -> Result<RestorationOutcome, AtomicKmsError> {
        if self.restored {
            return Ok(RestorationOutcome::AlreadyRestored);
        }
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        let outcome = restore_pipeline(fd, &self.discovery)?;
        self.restored = true;
        Ok(outcome)
    }

    pub const fn mode_blob_id(&self) -> BlobId {
        self.mode_blob.id()
    }

    pub const fn initial_property_count(&self) -> usize {
        self.initial_property_count
    }

    pub const fn test_only_us(&self) -> u64 {
        self.test_only_us
    }

    pub const fn initial_commit_us(&self) -> u64 {
        self.initial_commit_us
    }
}

fn handoff_mode_from_blob(bytes: &[u8]) -> Option<drm_sys::drm_mode_modeinfo> {
    if bytes.len() != std::mem::size_of::<drm_sys::drm_mode_modeinfo>() {
        return None;
    }
    // SAFETY: checked complete repr(C) DRM UAPI struct, consisting solely
    // of integer fields and a fixed-size character array. Alignment is not
    // guaranteed for blob bytes, hence read_unaligned.
    Some(unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) })
}

fn same_handoff_timing(a:&drm_sys::drm_mode_modeinfo,b:&drm_sys::drm_mode_modeinfo)->bool{
    a.clock==b.clock && a.hdisplay==b.hdisplay && a.hsync_start==b.hsync_start
    && a.hsync_end==b.hsync_end && a.htotal==b.htotal && a.hskew==b.hskew
    && a.vdisplay==b.vdisplay && a.vsync_start==b.vsync_start
    && a.vsync_end==b.vsync_end && a.vtotal==b.vtotal && a.vscan==b.vscan
    && a.flags==b.flags
}
#[cfg(test)]
#[test]
fn handoff_timing_requires_exact_physical_mode(){
    let a=drm_sys::drm_mode_modeinfo{clock:380950,hdisplay:1920,hsync_start:1968,hsync_end:2012,htotal:2080,
        vdisplay:1080,vsync_start:1083,vsync_end:1088,vtotal:1110,flags:5,..Default::default()};
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&a as *const drm_sys::drm_mode_modeinfo).cast::<u8>(),
            std::mem::size_of_val(&a),
        )
    };
    assert_eq!(handoff_mode_from_blob(bytes), Some(a));
    assert!(handoff_mode_from_blob(&bytes[..bytes.len()-1]).is_none());
    let mut b=a;
    b.name[0]=b'x' as i8;
    assert!(same_handoff_timing(&a,&b));
    b.clock-=1;
    assert!(!same_handoff_timing(&a,&b));
    b=a;b.vtotal+=1;
    assert!(!same_handoff_timing(&a,&b));
}

/// Primary-plane scaling for a composed frame of `width`x`height` on `mode`.
pub fn primary_scaling_for_mode(
    width: u32,
    height: u32,
    mode: &drm_sys::drm_mode_modeinfo,
) -> Option<AtomicPrimaryScaling> {
    AtomicPrimaryScaling::new(
        (width, height),
        (u32::from(mode.hdisplay), u32::from(mode.vdisplay)),
    )
}

pub fn initial_modeset_request_from_discovery(
    discovery: &AtomicDiscovery,
    mode_blob: BlobId,
    framebuffer: FramebufferId,
    geometry: AtomicPlaneGeometry,
) -> Result<AtomicRequest, AtomicKmsError> {
    initial_modeset_request_from_discovery_with_cursor(
        discovery,
        mode_blob,
        framebuffer,
        geometry,
        None,
    )
}

pub fn initial_modeset_request_from_discovery_with_cursor(
    discovery: &AtomicDiscovery,
    mode_blob: BlobId,
    framebuffer: FramebufferId,
    geometry: AtomicPlaneGeometry,
    cursor: Option<&AtomicCursorVisualState>,
) -> Result<AtomicRequest, AtomicKmsError> {
    let pipeline = &discovery.pipeline;
    let mut request = AtomicRequest::initial_modeset_for_pipeline(pipeline, mode_blob, framebuffer, geometry, cursor)?;
    request.set_managed_crtc_ctm(pipeline)?;
    Ok(request)
}

impl Drop for DrmAtomicBackend {
    fn drop(&mut self) {
        if self.restore_on_drop
            && !self.restored
            && let Err(error) = self.restore()
        {
            eprintln!("atomic KMS restore failed: {error}");
        }
    }
}

impl KmsBackendSelection {
    pub fn test_flip_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => {
                backend.commit_submitter().test_primary_with_presentation(
                    framebuffer,
                    token,
                    cursor,
                    presentation_mode,
                    content_type,
                )
            }
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot TEST_ONLY an Adaptive Sync presentation",
            )),
        }
    }

    pub fn test_flip_without_cursor_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend
                .commit_submitter()
                .test_primary_without_cursor_with_presentation(
                    framebuffer,
                    token,
                    presentation_mode,
                    content_type,
                ),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot TEST_ONLY an Adaptive Sync presentation",
            )),
        }
    }

    pub fn submit_flip_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend
                .commit_submitter()
                .submit_primary_with_presentation(
                    framebuffer,
                    token,
                    cursor,
                    None,
                    false,
                    false,
                    presentation_mode,
                    content_type,
                )
                .map(|_| ()),
            KmsDisplayBackend::Legacy(backend) => backend.submit_flip_with_mode(
                framebuffer,
                token,
                if presentation_mode.is_async() {
                    crate::native::drm::LegacyPageFlipMode::Async
                } else {
                    crate::native::drm::LegacyPageFlipMode::Vsync
                },
            ),
        }
    }

    pub fn submit_flip_with_presentation_mode(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        mode: crate::native::drm::LegacyPageFlipMode,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy presentation mode requested on Atomic KMS",
            )),
            KmsDisplayBackend::Legacy(backend) => {
                backend.submit_flip_with_mode(framebuffer, token, mode)
            }
        }
    }
}

fn rollback_pipeline(fd: BorrowedFd<'_>, discovery: &AtomicDiscovery) {
    if let Err(error) = restore_pipeline(fd, discovery) {
        eprintln!("atomic KMS startup rollback failed: {error}");
    }
}

fn restore_pipeline(
    fd: BorrowedFd<'_>,
    discovery: &AtomicDiscovery,
) -> Result<RestorationOutcome, AtomicKmsError> {
    let restore = discovery.snapshot.restore_request(&discovery.pipeline)?;
    let restore_test = AtomicSubmission {
        request: restore.clone(),
        flags: AtomicCommitFlags::initial_test(),
        user_data: 0,
    };
    if submit_atomic(
        fd,
        &restore_test,
        AtomicKmsErrorKind::RestoreFailed,
        "atomic restore TEST_ONLY commit",
    )
    .is_ok()
    {
        let restore_real = AtomicSubmission {
            request: restore,
            flags: AtomicCommitFlags::initial_real(),
            user_data: 0,
        };
        if submit_atomic(
            fd,
            &restore_real,
            AtomicKmsErrorKind::RestoreFailed,
            "atomic exact restore commit",
        )
        .is_ok()
        {
            return Ok(RestorationOutcome::Exact);
        }
    }
    let disable = AtomicRequest::safe_disable(&discovery.pipeline)?;
    let disable_test = AtomicSubmission {
        request: disable.clone(),
        flags: AtomicCommitFlags::initial_test(),
        user_data: 0,
    };
    submit_atomic(
        fd,
        &disable_test,
        AtomicKmsErrorKind::RestoreFailed,
        "atomic safe-disable TEST_ONLY commit",
    )?;
    let disable_real = AtomicSubmission {
        request: disable,
        flags: AtomicCommitFlags::initial_real(),
        user_data: 0,
    };
    submit_atomic(
        fd,
        &disable_real,
        AtomicKmsErrorKind::RestoreFailed,
        "atomic safe-disable commit",
    )?;
    Ok(RestorationOutcome::SafeDisable)
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum KmsDisplayBackend {
    Atomic(DrmAtomicBackend),
    Legacy(LegacyKmsBackend),
}

#[derive(Debug)]
pub struct KmsBackendSelection {
    pub requested: KmsPolicy,
    pub fallback_reason: Option<AtomicKmsError>,
    pub backend: KmsDisplayBackend,
}

impl KmsBackendSelection {
    pub fn discover_atomic_pipeline(
        fd: BorrowedFd<'_>,
        connector: ConnectorId,
        crtc: CrtcId,
        framebuffer_format: u32,
    ) -> Result<AtomicDiscovery, AtomicKmsError> {
        discover_atomic_pipeline(
            fd,
            AtomicDiscoveryRequest::new(connector, crtc, framebuffer_format),
        )
    }

    pub fn initialize_atomic_from_discovery(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
    ) -> Result<Self, AtomicKmsError> {
        let backend = DrmAtomicBackend::initialize_from_discovery(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
        )?;
        Ok(Self {
            requested: policy,
            fallback_reason: None,
            backend: KmsDisplayBackend::Atomic(backend),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_atomic_from_discovery_with_cursor(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let backend = DrmAtomicBackend::initialize_from_discovery_with_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            cursor,
        )?;
        Ok(Self {
            requested: policy,
            fallback_reason: None,
            backend: KmsDisplayBackend::Atomic(backend),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_atomic_from_discovery_with_fence(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        initial_in_fence: OwnedFd,
    ) -> Result<Self, AtomicKmsError> {
        Self::initialize_atomic_from_discovery_with_fence_and_cursor(
            fd,
            policy,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            initial_in_fence,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_atomic_from_discovery_with_fence_and_cursor(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        discovery: AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        initial_in_fence: OwnedFd,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<Self, AtomicKmsError> {
        let backend = DrmAtomicBackend::initialize_from_discovery_with_fence_and_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            Some(initial_in_fence),
            cursor,
        )?;
        Ok(Self {
            requested: policy,
            fallback_reason: None,
            backend: KmsDisplayBackend::Atomic(backend),
        })
    }

    pub fn test_atomic_modeset_from_discovery(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
    ) -> Result<(), AtomicKmsError> {
        Self::test_atomic_modeset_from_discovery_with_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            None,
        )
    }

    pub fn test_atomic_modeset_from_discovery_with_cursor(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        DrmAtomicBackend::test_initial_from_discovery_with_cursor(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            cursor,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn test_atomic_modeset_with_overlay_from_discovery(
        fd: BorrowedFd<'_>,
        discovery: &AtomicDiscovery,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
        overlay_framebuffer: FramebufferId,
        overlay_geometry: AtomicPlaneGeometry,
    ) -> Result<(), AtomicKmsError> {
        DrmAtomicBackend::test_initial_with_overlay_from_discovery(
            fd,
            discovery,
            mode,
            width,
            height,
            framebuffer,
            cursor,
            overlay_framebuffer,
            overlay_geometry,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        connector: ConnectorId,
        crtc: CrtcId,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer_format: u32,
        framebuffer: FramebufferId,
    ) -> Result<Self, AtomicKmsError> {
        if policy == KmsPolicy::Legacy {
            return Ok(Self {
                requested: policy,
                fallback_reason: None,
                backend: KmsDisplayBackend::Legacy(LegacyKmsBackend::initialize(
                    fd,
                    connector,
                    crtc,
                    mode,
                    framebuffer,
                )?),
            });
        }
        match Self::discover_atomic_pipeline(fd, connector, crtc, framebuffer_format) {
            Ok(discovery) => {
                match Self::initialize_atomic_from_discovery(
                    fd,
                    policy,
                    discovery,
                    mode,
                    width,
                    height,
                    framebuffer,
                ) {
                    Ok(selection) => Ok(selection),
                    Err(error) => match atomic_failure_action_after_discovery(policy) {
                        AtomicFailureAction::Fail => Err(error),
                        AtomicFailureAction::UseLegacy => unreachable!(
                            "successful Atomic discovery cannot fall back during initialization"
                        ),
                    },
                }
            }
            Err(error) => {
                let phase = error_phase(error.kind);
                if policy.on_atomic_failure(phase) == AtomicFailureAction::UseLegacy {
                    disable_atomic_client_capability(fd);
                    Ok(Self {
                        requested: policy,
                        fallback_reason: Some(error),
                        backend: KmsDisplayBackend::Legacy(LegacyKmsBackend::initialize(
                            fd,
                            connector,
                            crtc,
                            mode,
                            framebuffer,
                        )?),
                    })
                } else {
                    Err(error)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn initialize_legacy(
        fd: BorrowedFd<'_>,
        policy: KmsPolicy,
        fallback_reason: Option<AtomicKmsError>,
        connector: ConnectorId,
        crtc: CrtcId,
        mode: drm_sys::drm_mode_modeinfo,
        framebuffer: FramebufferId,
    ) -> Result<Self, AtomicKmsError> {
        Ok(Self {
            requested: policy,
            fallback_reason,
            backend: KmsDisplayBackend::Legacy(LegacyKmsBackend::initialize(
                fd,
                connector,
                crtc,
                mode,
                framebuffer,
            )?),
        })
    }

    pub const fn effective_kind(&self) -> KmsBackendKind {
        match self.backend {
            KmsDisplayBackend::Atomic(_) => KmsBackendKind::Atomic,
            KmsDisplayBackend::Legacy(_) => KmsBackendKind::Legacy,
        }
    }

    pub const fn async_page_flip_capable(&self) -> bool {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.discovery().optional.async_page_flip,
            KmsDisplayBackend::Legacy(backend) => backend.async_page_flip_capable(),
        }
    }

    /// Atomic VRR needs both the live connector capability value and the CRTC
    /// programming property. Legacy KMS has no independently qualified path.
    pub fn refresh_control_capabilities(&self) -> crate::native::refresh_control::RefreshControlCapabilities {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.discovery().pipeline.refresh_control_capabilities(),
            KmsDisplayBackend::Legacy(_) => Default::default(),
        }
    }

    pub fn atomic_vrr_capable(&self) -> bool {
        self.refresh_control_capabilities().variable_supported()
    }

    pub fn atomic_connector_vrr_capable(&self) -> bool {
        self.refresh_control_capabilities().connector_vrr
    }

    pub fn atomic_crtc_vrr_property_available(&self) -> bool {
        self.refresh_control_capabilities().crtc_vrr
    }

    pub fn resolved_content_type(&self, requested: DrmContentType) -> DrmContentType {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend)
                if backend
                    .discovery
                    .pipeline
                    .connector_props
                    .content_type_value(requested.as_str())
                    .is_some() =>
            {
                requested
            }
            KmsDisplayBackend::Atomic(_) => DrmContentType::Graphics,
            KmsDisplayBackend::Legacy(_) => requested,
        }
    }

    pub fn atomic_commit_submitter(&self) -> Option<AtomicCommitSubmitter> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => Some(backend.commit_submitter()),
            KmsDisplayBackend::Legacy(_) => None,
        }
    }

    pub fn submit_flip_with_cursor(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => {
                backend.submit_flip_with_cursor(framebuffer, token, cursor)
            }
            KmsDisplayBackend::Legacy(backend) => backend.submit_flip(framebuffer, token),
        }
    }

    pub fn submit_atomic_flip(
        &self,
        request: AtomicFlipRequest,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.submit_atomic_flip(request),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot submit an explicit-fence Atomic flip",
            )),
        }
    }

    pub fn submit_cursor_flip(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        token: PageFlipToken,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.submit_cursor_flip(cursor, token),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot submit an Atomic cursor-plane update",
            )),
        }
    }

    pub fn test_atomic_cursor_flip(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.test_atomic_cursor_flip(cursor),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot test an Atomic cursor-plane update",
            )),
        }
    }

    pub fn test_atomic_cursor_flip_with_presentation(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => {
                backend
                    .commit_submitter()
                    .test_cursor(cursor, mode, content_type)
            }
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot TEST_ONLY an Atomic cursor update",
            )),
        }
    }

    pub fn submit_cursor_flip_with_presentation(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        token: PageFlipToken,
        mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend
                .commit_submitter()
                .submit_cursor(cursor, token, false, mode, content_type)
                .map(|_| ()),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot submit an Atomic cursor update",
            )),
        }
    }

    pub fn restore(&mut self) -> Result<RestorationOutcome, AtomicKmsError> {
        match &mut self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.restore(),
            KmsDisplayBackend::Legacy(backend) => backend.restore(),
        }
    }

    pub fn recover(&self, framebuffer: FramebufferId) -> Result<(), AtomicKmsError> {
        self.recover_with_cursor(framebuffer, None)
    }

    pub fn recover_with_cursor(
        &self,
        framebuffer: FramebufferId,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.recover_with_cursor(framebuffer, cursor),
            KmsDisplayBackend::Legacy(backend) => backend.recover(framebuffer),
        }
    }

    pub fn disarm_drm_io(&mut self) {
        match &mut self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.disarm_drm_io(),
            KmsDisplayBackend::Legacy(backend) => backend.disarm_drm_io(),
        }
    }

    pub const fn atomic(&self) -> Option<&DrmAtomicBackend> {
        match &self.backend {
            KmsDisplayBackend::Atomic(backend) => Some(backend),
            KmsDisplayBackend::Legacy(_) => None,
        }
    }

    pub fn prepare_runtime_modeset_candidate(
        &self,
        mode: drm_sys::drm_mode_modeinfo,
        width: u32,
        height: u32,
        framebuffer: FramebufferId,
        cursor: Option<AtomicCursorVisualState>,
    ) -> Result<PreparedAtomicRuntimeModeset<DrmModeBlobIo>, AtomicKmsError> {
        self.atomic()
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "legacy KMS does not support runtime Atomic mode selection",
                )
            })?
            .prepare_runtime_modeset_candidate(mode, width, height, framebuffer, cursor)
    }

    pub fn test_runtime_modeset_candidate(
        &self,
        candidate: &mut PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        self.atomic()
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "legacy KMS does not support runtime Atomic mode selection",
                )
            })?
            .test_runtime_modeset_candidate(candidate)
    }

    pub fn commit_runtime_modeset_candidate(
        &self,
        candidate: &mut PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        self.atomic()
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "legacy KMS does not support runtime Atomic mode selection",
                )
            })?
            .commit_runtime_modeset_candidate(candidate)
    }

    /// Finalizes state after this selection accepted a real Atomic modeset.
    ///
    /// A successful `commit_runtime_modeset_candidate` is only possible when
    /// this selection is `Atomic`; the selection is owned by the runtime and
    /// cannot change between that commit and this synchronous finalization.
    /// Keep this post-commit operation infallible so callers cannot recover
    /// with kernel state advanced but runtime state still on the old mode.
    pub fn adopt_committed_runtime_modeset_candidate(
        &mut self,
        candidate: PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) {
        match &mut self.backend {
            KmsDisplayBackend::Atomic(backend) => {
                backend.adopt_committed_runtime_modeset_candidate(candidate);
            }
            KmsDisplayBackend::Legacy(_) => {
                unreachable!("successful runtime Atomic commit requires the Atomic backend")
            }
        }
    }

    pub fn adopt_runtime_modeset_candidate(
        &mut self,
        candidate: PreparedAtomicRuntimeModeset<DrmModeBlobIo>,
    ) -> Result<(), AtomicKmsError> {
        match &mut self.backend {
            KmsDisplayBackend::Atomic(backend) => {
                backend.adopt_runtime_modeset_candidate(candidate)
            }
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS does not support runtime Atomic mode selection",
            )),
        }
    }

    pub fn rediscover_atomic_pipeline_for_recovery(
        &mut self,
        fd: BorrowedFd<'_>,
    ) -> Result<(), AtomicKmsError> {
        match &mut self.backend {
            KmsDisplayBackend::Atomic(backend) => backend.rediscover_pipeline_for_recovery(fd),
            KmsDisplayBackend::Legacy(_) => Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "legacy KMS cannot rediscover an Atomic output pipeline",
            )),
        }
    }
}

pub const fn atomic_failure_action_after_discovery(_policy: KmsPolicy) -> AtomicFailureAction {
    AtomicFailureAction::Fail
}

fn error_phase(kind: AtomicKmsErrorKind) -> AtomicFailurePhase {
    match kind {
        AtomicKmsErrorKind::Unsupported => AtomicFailurePhase::Capability,
        AtomicKmsErrorKind::TestOnlyRejected => AtomicFailurePhase::TestOnly,
        AtomicKmsErrorKind::InitialCommitRejected => AtomicFailurePhase::InitialCommit,
        AtomicKmsErrorKind::MissingObject
        | AtomicKmsErrorKind::MissingProperty
        | AtomicKmsErrorKind::DuplicateProperty
        | AtomicKmsErrorKind::MalformedPropertyBlob
        | AtomicKmsErrorKind::NoCompatiblePrimaryPlane
        | AtomicKmsErrorKind::InvalidGeometry
        | AtomicKmsErrorKind::BlobCreation => AtomicFailurePhase::Discovery,
        AtomicKmsErrorKind::InvalidPolicy
        | AtomicKmsErrorKind::DuplicateAssignment
        | AtomicKmsErrorKind::AlreadyPending
        | AtomicKmsErrorKind::FlipRejected
        | AtomicKmsErrorKind::Busy
        | AtomicKmsErrorKind::PermissionOrSession
        | AtomicKmsErrorKind::DeviceLost
        | AtomicKmsErrorKind::RestoreFailed
        | AtomicKmsErrorKind::Io => AtomicFailurePhase::Runtime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_device_and_internal_errors_never_trigger_auto_fallback() {
        for kind in [
            AtomicKmsErrorKind::PermissionOrSession,
            AtomicKmsErrorKind::DeviceLost,
            AtomicKmsErrorKind::DuplicateAssignment,
            AtomicKmsErrorKind::AlreadyPending,
            AtomicKmsErrorKind::Io,
        ] {
            assert_eq!(
                KmsPolicy::Auto.on_atomic_failure(error_phase(kind)),
                AtomicFailureAction::Fail
            );
        }
    }
}
