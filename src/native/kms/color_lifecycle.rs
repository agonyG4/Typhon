//! Explicit modern-color lifecycle for a restricted SDR, single-output
//! session. No automatic client-cap activation, no legacy fallback on a
//! modified file description, and no implicit display-state commit in lifecycle Drop.
use super::color_executor::{ModernPrimaryExecutor, verify_framebuffer_metadata};
use super::color_program::{ColorBlobIo, OwnedColorBlobIo};
use super::color_session::OwnedModernColorSession;
use super::color_transaction::{ColorProgramCache, ColorProgramScope};
use super::{
    AtomicCommitFlags, AtomicCursorVisualState, AtomicDiscovery, AtomicKmsError,
    AtomicKmsErrorKind, AtomicPipelineProperties, AtomicPipelineSnapshot, AtomicPlaneGeometry,
    AtomicPlaneRole, AtomicRequest, AtomicSubmission, BlobId, ConnectorId, CrtcId, DrmProperty,
    FramebufferId, PlaneId, RestorationOutcome,
};
use crate::core::OutputId;
use std::{
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    sync::Arc,
};

fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ActiveColorOutput {
    pub output: OutputId,
    pub epoch: u64,
    pub connector: ConnectorId,
    pub crtc: CrtcId,
    pub plane: PlaneId,
    pub color: DisplayColorBaseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModernColorPhase {
    Prepared,
    Active,
    RecoveryRequired,
    Finished,
}

/// ACTIVE-only power transitions do not retire plane or blob ownership.
/// The generation invalidates every pre-DPMS TEST_ONLY receipt.
#[derive(Default)]
pub(super) struct ModernPowerState {
    generation: u64,
    off_mode: Option<u64>,
}
impl ModernPowerState {
    pub(super) fn powered_generation(&self) -> Result<u64, AtomicKmsError> {
        if self.off_mode.is_some() {
            return Err(invalid("modern output powered off"));
        }
        Ok(self.generation)
    }
    fn prepare(&self, enabled: bool, active: u64, mode: u64) -> Result<u64, AtomicKmsError> {
        if mode == 0
            || match self.off_mode {
                None => enabled || active != 1,
                Some(expected) => !enabled || active != 0 || mode != expected,
            }
        {
            return Err(invalid("modern power state or retained mode mismatch"));
        }
        self.generation
            .checked_add(1)
            .ok_or_else(|| invalid("modern power generation exhausted"))
    }
    fn complete(&mut self, enabled: bool, mode: u64, generation: u64) {
        self.generation = generation;
        self.off_mode = (!enabled).then_some(mode);
    }
}

/// An exact inherited restore is only allowed when the caller retains
/// the original primary/cursor framebuffer owners. Otherwise disable
/// the selected output instead of trusting a potentially recycled FB ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModernRestorePolicy {
    RestoreRetainedInherited,
    SafeDisable,
}

/// Mode blobs are owned on the same file description, including a copy
/// of the inherited mode. The original kernel blob ID may disappear after
/// replacement. No raw-FD cleanup after a descriptor closes.
struct OwnedModeBlob {
    io: OwnedColorBlobIo,
    id: BlobId,
}
impl OwnedModeBlob {
    fn from_bytes(
        session: &OwnedModernColorSession,
        bytes: &mut [u8],
    ) -> Result<Self, AtomicKmsError> {
        if bytes.len() != std::mem::size_of::<drm_sys::drm_mode_modeinfo>() {
            return Err(invalid("invalid inherited mode blob length"));
        }
        let io = session.blob_io();
        let id = io.create(bytes)?;
        Ok(Self { io, id })
    }
    fn from_mode(
        session: &OwnedModernColorSession,
        mode: &drm_sys::drm_mode_modeinfo,
    ) -> Result<Self, AtomicKmsError> {
        let mut mode = *mode;
        // Same repr(C) integer-only UAPI serialization as DrmModeBlobIo.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(
                (&mut mode as *mut drm_sys::drm_mode_modeinfo).cast::<u8>(),
                std::mem::size_of::<drm_sys::drm_mode_modeinfo>(),
            )
        };
        Self::from_bytes(session, bytes)
    }
}
impl Drop for OwnedModeBlob {
    fn drop(&mut self) {
        self.io.destroy(self.id);
    }
}

/// Owned copy of a CRTC matrix, or explicit identity. Keep the file
/// description alive and release the blob only after the blocking boundary.
pub(super) struct OwnedCtmValue {
    io: OwnedColorBlobIo,
    blob: Option<BlobId>,
}
impl OwnedCtmValue {
    fn from_bytes(
        session: &OwnedModernColorSession,
        bytes: Option<&mut [u8]>,
    ) -> Result<Self, AtomicKmsError> {
        let io = session.blob_io();
        let blob = match bytes {
            Some(bytes) if bytes.len() == 72 => Some(io.create(bytes)?),
            Some(_) => return Err(invalid("invalid CRTC CTM blob length")),
            None => None,
        };
        Ok(Self { io, blob })
    }
    fn value(&self) -> u64 {
        self.blob.map_or(0, |id| u64::from(id.get()))
    }
}
impl Drop for OwnedCtmValue {
    fn drop(&mut self) {
        if let Some(id) = self.blob {
            self.io.destroy(id);
        }
    }
}

fn ctm_bytes(matrix: [u64; 9]) -> [u8; 72] {
    let mut bytes = [0; 72];
    for (chunk, word) in bytes.chunks_exact_mut(8).zip(matrix) {
        chunk.copy_from_slice(&word.to_ne_bytes());
    }
    bytes
}

#[derive(Clone, Copy)]
pub struct ModernModesetFrame<'a> {
    pub scope: ColorProgramScope,
    pub mode: &'a drm_sys::drm_mode_modeinfo,
    pub framebuffer: FramebufferId,
    pub cursor: Option<&'a AtomicCursorVisualState>,
    pub input_fence: Option<BorrowedFd<'a>>,
}

struct Baseline {
    snapshot: AtomicPipelineSnapshot,
    _mode: Option<OwnedModeBlob>,
    rotation: Option<u64>,
    cursor_rotation: Option<u64>,
    ctm: Option<OwnedCtmValue>,
}

fn value(props: &[DrmProperty], name: &str) -> Option<u64> {
    props.iter().find(|p| p.name() == name).map(|p| p.value)
}

/// Exact timing, not merely the rounded refresh rate or mode name.
fn same_timing(a: &drm_sys::drm_mode_modeinfo, b: &drm_sys::drm_mode_modeinfo) -> bool {
    a.clock == b.clock
        && a.hdisplay == b.hdisplay
        && a.hsync_start == b.hsync_start
        && a.hsync_end == b.hsync_end
        && a.htotal == b.htotal
        && a.hskew == b.hskew
        && a.vdisplay == b.vdisplay
        && a.vsync_start == b.vsync_start
        && a.vsync_end == b.vsync_end
        && a.vtotal == b.vtotal
        && a.vscan == b.vscan
        && a.flags == b.flags
}

fn advertised_mode(
    session: &OwnedModernColorSession,
    connector: ConnectorId,
    expected: &drm_sys::drm_mode_modeinfo,
) -> Result<(), AtomicKmsError> {
    let mut modes = Vec::new();
    let info = drm_ffi::mode::get_connector(
        session.fd(),
        connector.get(),
        None,
        None,
        Some(&mut modes),
        None,
        false,
    )
    .map_err(|e| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::DeviceLost,
            format!("modern connector mode inventory: {e}"),
        )
        .with_errno(e.raw_os_error())
    })?;
    if info.connection != 1 || !modes.iter().any(|mode| same_timing(mode, expected)) {
        return Err(invalid(
            "modern connector no longer advertises exact mode timing",
        ));
    }
    Ok(())
}

fn verify_retained_output(
    session: &OwnedModernColorSession,
    p: &AtomicPipelineProperties,
    mode: &drm_sys::drm_mode_modeinfo,
) -> Result<(), AtomicKmsError> {
    let fd = session.fd();
    let crtc = super::object_properties(fd, p.crtc.get(), drm_sys::DRM_MODE_OBJECT_CRTC)?;
    let connector =
        super::object_properties(fd, p.connector.get(), drm_sys::DRM_MODE_OBJECT_CONNECTOR)?;
    let primary = super::object_properties(fd, p.plane.get(), drm_sys::DRM_MODE_OBJECT_PLANE)?;
    let bound = u64::from(p.crtc.get());
    if value(&crtc, "ACTIVE") != Some(1)
        || value(&connector, "CRTC_ID") != Some(bound)
        || value(&primary, "CRTC_ID") != Some(bound)
        || !value(&primary, "FB_ID").is_some_and(|id| id != 0)
        || connector
            .iter()
            .find(|p| p.name() == "link-status")
            .is_some_and(|p| {
                !p.enums
                    .iter()
                    .any(|e| e.name == "Good" && e.value == p.value)
            })
    {
        return Err(invalid(
            "modern retained output no longer active or link unhealthy",
        ));
    }
    let live = drm_ffi::mode::get_crtc(fd, p.crtc.get()).map_err(|e| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::DeviceLost,
            format!("modern retained CRTC: {e}"),
        )
        .with_errno(e.raw_os_error())
    })?;
    if live.mode_valid == 0 || !same_timing(&live.mode, mode) {
        return Err(invalid("modern retained output timing changed"));
    }
    Ok(())
}

fn read_sink_edid(
    session: &OwnedModernColorSession,
    connector: ConnectorId,
) -> Result<Option<Vec<u8>>, AtomicKmsError> {
    let props = super::object_properties(
        session.fd(),
        connector.get(),
        drm_sys::DRM_MODE_OBJECT_CONNECTOR,
    )?;
    match value(&props, "EDID") {
        Some(id) if id != 0 => {
            let id = u32::try_from(id).map_err(|_| invalid("invalid EDID blob ID"))?;
            Ok(Some(super::property_blob(session.fd(), id)?))
        }
        _ => Ok(None),
    }
}

fn same_known_sink(before: Option<&[u8]>, after: Option<&[u8]>) -> bool {
    matches!((before,after),(Some(a),Some(b)) if !a.is_empty() && a==b)
}

/// Only this output's selected primary, cursor and admitted overlays may be attached.
/// Do not detach a plane or clone connector owned by another output.
pub(super) fn verify_topology(
    session: &OwnedModernColorSession,
    p: &AtomicPipelineProperties,
) -> Result<(), AtomicKmsError> {
    let fd = session.fd();
    let crtc = u64::from(p.crtc.get());
    let mut ids = Vec::new();
    drm_ffi::mode::get_plane_resources(fd, Some(&mut ids)).map_err(|e| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::DeviceLost,
            format!("modern plane resources: {e}"),
        )
    })?;
    if ids.len() != session.inventory().planes().len()
        || ids.iter().any(|id| {
            !session
                .inventory()
                .planes()
                .iter()
                .any(|plane| plane.plane.get() == *id)
        })
    {
        return Err(invalid("modern plane inventory changed"));
    }
    for plane in session.inventory().planes() {
        let props =
            super::object_properties(fd, plane.plane.get(), drm_sys::DRM_MODE_OBJECT_PLANE)?;
        let bound = value(&props, "CRTC_ID").ok_or_else(|| invalid("missing plane CRTC_ID"))?;
        let selected = plane.plane == p.plane
            || p.cursor_plane
                .as_ref()
                .is_some_and(|cursor| cursor.plane_id == plane.plane.get());
        let overlay = p
            .overlay_planes
            .iter()
            .any(|overlay| overlay.plane_id == plane.plane);
        let selected = selected || overlay;
        if selected
            && (bound == crtc || bound == 0)
            && value(&props, "COLOR_PIPELINE")
                .is_some_and(|root| !session.accepts_root(plane.plane, root))
        {
            return Err(invalid("active overlay has an unowned color program"));
        }
        if (selected && bound != 0 && bound != crtc) || (!selected && bound == crtc) {
            return Err(invalid("modern output has foreign plane ownership"));
        }
    }
    let mut connectors = Vec::new();
    drm_ffi::mode::get_resources(fd, None, None, Some(&mut connectors), None).map_err(|e| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::DeviceLost,
            format!("modern connector resources: {e}"),
        )
    })?;
    if !connectors.contains(&p.connector.get()) {
        return Err(invalid("modern connector disappeared"));
    }
    for connector in connectors {
        let props = super::object_properties(fd, connector, drm_sys::DRM_MODE_OBJECT_CONNECTOR)?;
        let bound = value(&props, "CRTC_ID").ok_or_else(|| invalid("missing connector CRTC_ID"))?;
        if (connector == p.connector.get() && bound != 0 && bound != crtc)
            || (connector != p.connector.get() && bound == crtc)
        {
            return Err(invalid(
                "modern output cannot own cloned or foreign connector",
            ));
        }
    }
    Ok(())
}

/// Inspect only admitted overlays. Never detach an overlay on another CRTC.
pub(super) fn active_overlays(
    session: &OwnedModernColorSession,
    p: &AtomicPipelineProperties,
) -> Result<smallvec::SmallVec<[super::PlaneId; 4]>, AtomicKmsError> {
    let mut active = smallvec::SmallVec::new();
    for overlay in &p.overlay_planes {
        let props = super::object_properties(
            session.fd(),
            overlay.plane_id.get(),
            drm_sys::DRM_MODE_OBJECT_PLANE,
        )?;
        let root = value(&props, "COLOR_PIPELINE").unwrap_or(0);
        if !session.accepts_root(overlay.plane_id, root) {
            return Err(invalid("unowned overlay color state"));
        }
        match value(&props, "CRTC_ID") {
            Some(0) if root == 0 => {}
            Some(0) => active.push(overlay.plane_id), // reset a retained selector too
            Some(crtc) if crtc == u64::from(p.crtc.get()) => active.push(overlay.plane_id),
            _ => return Err(invalid("overlay ownership changed")),
        }
    }
    Ok(active)
}

fn detach_active_overlays(
    session: &OwnedModernColorSession,
    p: &AtomicPipelineProperties,
    request: &mut AtomicRequest,
) -> Result<(), AtomicKmsError> {
    for id in active_overlays(session, p)? {
        request.append_overlay_update(p, super::AtomicOverlayUpdate::Detach { plane_id: id })?;
    }
    Ok(())
}

/// The pre-existing common CRTC transform is preserved, not replaced or
/// interpreted as identity. Plane programs must be equivalent upstream
/// of this common transform. Blob IDs remain referenced by the live CRTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DisplayColorBaseline {
    ctm: Option<u64>,
    gamma: Option<u64>,
    degamma: Option<u64>,
    hdr: Option<u64>,
    colorspace: Option<u64>,
    max_bpc: Option<u64>,
}
impl DisplayColorBaseline {
    pub(super) fn capture(
        session: &OwnedModernColorSession,
        p: &AtomicPipelineProperties,
    ) -> Result<Self, AtomicKmsError> {
        let crtc =
            super::object_properties(session.fd(), p.crtc.get(), drm_sys::DRM_MODE_OBJECT_CRTC)?;
        let connector = super::object_properties(
            session.fd(),
            p.connector.get(),
            drm_sys::DRM_MODE_OBJECT_CONNECTOR,
        )?;
        if value(&connector, "HDR_OUTPUT_METADATA").is_some_and(|v| v != 0)
            || connector
                .iter()
                .find(|prop| prop.name() == "Colorspace")
                .is_some_and(|prop| {
                    !prop
                        .enums
                        .iter()
                        .any(|e| e.name == "Default" && e.value == prop.value)
                })
        {
            return Err(invalid("modern lifecycle requires default SDR connector"));
        }
        Ok(Self {
            ctm: value(&crtc, "CTM"),
            gamma: value(&crtc, "GAMMA_LUT"),
            degamma: value(&crtc, "DEGAMMA_LUT"),
            hdr: value(&connector, "HDR_OUTPUT_METADATA"),
            colorspace: value(&connector, "Colorspace"),
            max_bpc: value(&connector, "max bpc"),
        })
    }
    pub(super) fn verify(
        self,
        session: &OwnedModernColorSession,
        p: &AtomicPipelineProperties,
    ) -> Result<(), AtomicKmsError> {
        let mut expected = self;
        if let Some(ctm) = session
            .common_ctm
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            expected.ctm = Some(ctm.value());
        }
        if expected != Self::capture(session, p)? {
            return Err(invalid("common display color state changed"));
        }
        Ok(())
    }
}

fn power_request(
    p: &AtomicPipelineProperties,
    enabled: bool,
    reassert: bool,
    mode: u64,
) -> Result<AtomicRequest, AtomicKmsError> {
    if mode == 0 || (reassert && !enabled) {
        return Err(invalid("invalid modern power request"));
    }
    let mut request = AtomicRequest::new();
    request.set_crtc(p.crtc, p.crtc_props.active, u64::from(enabled))?;
    if reassert {
        request.set_crtc(p.crtc, p.crtc_props.mode_id, mode)?;
        request.set_connector(
            p.connector,
            p.connector_props.crtc_id,
            u64::from(p.crtc.get()),
        )?;
    }
    Ok(request)
}

fn paired_submit(
    request: AtomicRequest,
    mut submit: impl FnMut(&AtomicSubmission, AtomicKmsErrorKind) -> Result<(), AtomicKmsError>,
) -> Result<(), AtomicKmsError> {
    let test = AtomicSubmission {
        request: request.clone(),
        flags: AtomicCommitFlags::initial_test(),
        user_data: 0,
    };
    submit(&test, AtomicKmsErrorKind::TestOnlyRejected)?;
    let real = AtomicSubmission {
        request,
        flags: AtomicCommitFlags::initial_real(),
        user_data: 0,
    };
    submit(&real, AtomicKmsErrorKind::InitialCommitRejected)
}

fn can_safe_disable(error: &AtomicKmsError) -> bool {
    matches!(
        error.kind,
        AtomicKmsErrorKind::TestOnlyRejected | AtomicKmsErrorKind::InitialCommitRejected
    ) && matches!(
        error.raw_os_error(),
        Some(libc::EINVAL | libc::ENOENT | libc::ENOSPC)
    )
}

fn restore_or_disable(
    restore: AtomicRequest,
    disable: impl FnOnce() -> Result<AtomicRequest, AtomicKmsError>,
    mut submit: impl FnMut(AtomicRequest) -> Result<(), AtomicKmsError>,
) -> Result<RestorationOutcome, AtomicKmsError> {
    match submit(restore) {
        Ok(()) => Ok(RestorationOutcome::Exact),
        Err(error) if can_safe_disable(&error) => {
            submit(disable()?)?;
            Ok(RestorationOutcome::SafeDisable)
        }
        Err(error) => Err(error),
    }
}

/// Evidence of a completed blocking identity modeset, scoped to the same
/// DRM file description and output. Construction is private; neither
/// TEST_ONLY nor software revocation can produce this evidence.
pub struct ModernColorBoundary {
    session: Arc<()>,
    output: OutputId,
    crtc: u32,
    epoch: u64,
    planes: smallvec::SmallVec<[PlaneId; 8]>,
}
impl ModernColorBoundary {
    #[cfg(test)]
    fn covers_scope(&self, session: &Arc<()>, scope: ColorProgramScope) -> bool {
        Arc::ptr_eq(&self.session, session) && self.covers_plane(scope)
    }
    fn covers_plane(&self, scope: ColorProgramScope) -> bool {
        scope.output == self.output
            && scope.crtc == self.crtc
            && scope.epoch < self.epoch
            && self.planes.contains(&scope.plane)
            && scope.role != AtomicPlaneRole::Cursor
    }
    pub fn retires(&self, transition: &super::color_session::OwnedColorTransition) -> bool {
        transition.belongs_to(&self.session)
            && self.covers_plane(
                transition.scope_for(super::color_transaction::ColorTransitionKind::Apply),
            )
            && self.covers_plane(
                transition.scope_for(super::color_transaction::ColorTransitionKind::Restore),
            )
    }
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
}

/// Caller must stop/join the worker and retain scanout owners through the
/// successful blocking boundary. Exclusive session Arc ownership prevents
/// a live modern executor from racing a lifecycle commit. A failed boundary
/// is NOT permission to release framebuffers or hand the device back.
pub struct ModernColorLifecycle {
    session: Arc<OwnedModernColorSession>,
    pipeline: AtomicPipelineProperties,
    baseline: Baseline,
    color: DisplayColorBaseline,
    output: OutputId,
    phase: ModernColorPhase,
    last_epoch: u64,
    sink_edid: Option<Vec<u8>>,
}

impl ModernColorLifecycle {
    /// Takes an already-modern, caller-owned DRM file description. No
    /// capability enablement or ioctl modifying display state here.
    pub fn discover(
        fd: OwnedFd,
        connector: ConnectorId,
        crtc: CrtcId,
        format: u32,
        output: OutputId,
    ) -> Result<Self, AtomicKmsError> {
        let session = Arc::new(OwnedModernColorSession::discover(fd)?);
        let discovery = AtomicDiscovery::discover(session.fd(), connector, crtc, format)?;
        let mut pipeline = discovery.pipeline;
        if pipeline.plane_props.color_pipeline.is_none() || pipeline.primary_scaling.is_some() {
            return Err(invalid("modern lifecycle primary unavailable"));
        }
        // Inherited overlays are not captured: reject any active on this
        // CRTC. Admit only initially unbound compatible overlay planes.
        let candidates = std::mem::take(&mut pipeline.overlay_planes);
        verify_topology(&session, &pipeline)?;
        for overlay in candidates {
            let props = super::object_properties(
                session.fd(),
                overlay.plane_id.get(),
                drm_sys::DRM_MODE_OBJECT_PLANE,
            )?;
            if value(&props, "CRTC_ID") == Some(0) {
                pipeline.overlay_planes.push(overlay);
            }
        }
        let color = DisplayColorBaseline::capture(&session, &pipeline)?;
        let sink_edid = read_sink_edid(&session, connector)?;
        let ctm = match color.ctm {
            Some(0) => Some(OwnedCtmValue::from_bytes(&session, None)?),
            Some(id) => {
                let id = u32::try_from(id).map_err(|_| invalid("invalid inherited CTM ID"))?;
                let mut bytes = super::property_blob(session.fd(), id)?;
                Some(OwnedCtmValue::from_bytes(&session, Some(&mut bytes))?)
            }
            None => None,
        };
        let mut snapshot = discovery.snapshot;
        if pipeline.cursor_plane.is_some() && snapshot.cursor.is_none() {
            return Err(invalid("missing inherited cursor snapshot"));
        }
        let props = super::object_properties(
            session.fd(),
            pipeline.plane.get(),
            drm_sys::DRM_MODE_OBJECT_PLANE,
        )?;
        let rotation = value(&props, "rotation");
        let cursor_rotation = if let Some(cursor) = &pipeline.cursor_plane {
            value(
                &super::object_properties(
                    session.fd(),
                    cursor.plane_id,
                    drm_sys::DRM_MODE_OBJECT_PLANE,
                )?,
                "rotation",
            )
        } else {
            None
        };
        if pipeline.plane_props.rotation.is_some() != rotation.is_some()
            || pipeline.cursor_plane.as_ref().is_some_and(|cursor| {
                cursor.property_ids.rotation.is_some() != cursor_rotation.is_some()
            })
        {
            return Err(invalid("missing inherited rotation snapshot"));
        }
        let mode = if snapshot.crtc_mode_id != 0 {
            let id = u32::try_from(snapshot.crtc_mode_id)
                .map_err(|_| invalid("invalid mode blob ID"))?;
            let mut bytes = super::property_blob(session.fd(), id)?;
            let blob = OwnedModeBlob::from_bytes(&session, &mut bytes)?;
            snapshot.crtc_mode_id = u64::from(blob.id.get());
            Some(blob)
        } else {
            None
        };
        Ok(Self {
            session,
            pipeline,
            baseline: Baseline {
                snapshot,
                _mode: mode,
                rotation,
                cursor_rotation,
                ctm,
            },
            color,
            output,
            phase: ModernColorPhase::Prepared,
            last_epoch: 0,
            sink_edid,
        })
    }

    /// Read-only revalidation of the current output after a DRM uevent.
    /// A different sink, removed timing, changed object authority or
    /// connector color state requires a new lifecycle. No legacy refresh.
    pub fn revalidate_hotplug(
        &self,
        mode: &drm_sys::drm_mode_modeinfo,
    ) -> Result<(), AtomicKmsError> {
        if self.phase != ModernColorPhase::Active {
            return Err(invalid("modern hotplug requires active session"));
        }
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        verify_topology(&self.session, &self.pipeline)?;
        self.color.verify(&self.session, &self.pipeline)?;
        self.session.powered_generation()?;
        advertised_mode(&self.session, self.pipeline.connector, mode)?;
        verify_retained_output(&self.session, &self.pipeline, mode)?;
        let now = read_sink_edid(&self.session, self.pipeline.connector)?;
        if !same_known_sink(self.sink_edid.as_deref(), now.as_deref()) {
            return Err(invalid(
                "modern hotplug sink identity changed or unavailable",
            ));
        }
        Ok(())
    }

    /// Must run at the worker's idle control boundary. Keep the same
    /// framebuffer, colorop and CTM owners on both sides of DPMS. The
    /// retry may reassert only the exact still-retained connector/mode;
    /// it is not a legacy modeset and never produces retirement evidence.
    pub fn set_display_power(
        &mut self,
        enabled: bool,
        reassert: bool,
    ) -> Result<(), AtomicKmsError> {
        self.set_display_power_with_ctm(enabled, reassert, None)
    }

    /// Optional common CTM is committed with ACTIVE, not after wake.
    pub fn set_display_power_with_ctm(
        &mut self,
        enabled: bool,
        reassert: bool,
        matrix: Option<Option<[u64; 9]>>,
    ) -> Result<(), AtomicKmsError> {
        if self.phase != ModernColorPhase::Active || (reassert && !enabled) || (matrix.is_some() && !enabled) {
            return Err(invalid("modern power requires active lifecycle"));
        }
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut power = self.session.power.lock().unwrap_or_else(|p| p.into_inner());
        let p = &self.pipeline;
        verify_topology(&self.session, p)?;
        self.color.verify(&self.session, p)?;
        let crtc = super::object_properties(
            self.session.fd(),
            p.crtc.get(),
            drm_sys::DRM_MODE_OBJECT_CRTC,
        )?;
        let active = value(&crtc, "ACTIVE").ok_or_else(|| invalid("missing modern ACTIVE"))?;
        let mode = value(&crtc, "MODE_ID").ok_or_else(|| invalid("missing modern MODE_ID"))?;
        let connector = super::object_properties(
            self.session.fd(),
            p.connector.get(),
            drm_sys::DRM_MODE_OBJECT_CONNECTOR,
        )?;
        if value(&connector, "CRTC_ID") != Some(u64::from(p.crtc.get())) {
            return Err(invalid("modern DPMS connector binding changed"));
        }
        let generation = power.prepare(enabled, active, mode)?;
        let mut request = power_request(p, enabled, reassert, mode)?;
        let mut bytes = matrix.flatten().map(ctm_bytes);
        let candidate = if matrix.is_some() {
            let property = p.crtc_props.ctm.ok_or_else(|| invalid("CRTC CTM unavailable"))?;
            let candidate = OwnedCtmValue::from_bytes(&self.session, bytes.as_mut().map(|b| b.as_mut_slice()))?;
            request.set_crtc(p.crtc, property, candidate.value())?;
            Some(candidate)
        } else { None };
        let revision = super::color::managed_crtc_ctm_revision()
            .ok_or_else(|| invalid("unstable color revision"))?;
        paired_submit(request, |submission, kind| {
            if super::color::managed_crtc_ctm_revision() != Some(revision) {
                return Err(invalid("modern DPMS color revision changed"));
            }
            super::submit_atomic(self.session.fd(), submission, kind, "modern display power")
        })?;
        power.complete(enabled, mode, generation);
        if let Some(candidate) = candidate {
            super::color::set_managed_crtc_ctm(candidate.blob);
            *self.session.common_ctm.lock().unwrap_or_else(|p| p.into_inner()) = Some(candidate);
        }
        Ok(())
    }

    pub fn supports_common_ctm(&self) -> bool {
        self.pipeline.crtc_props.ctm.is_some()
    }

    /// Runtime must stop new admission and ensure no accepted pageflip
    /// is pending. Serialize with modern test/submit and publish the new
    /// managed revision only after the blocking commit succeeds.
    pub fn commit_common_ctm(&mut self, matrix: Option<[u64; 9]>) -> Result<(), AtomicKmsError> {
        if self.phase != ModernColorPhase::Active {
            return Err(invalid("modern common CTM requires active session"));
        }
        let property = self
            .pipeline
            .crtc_props
            .ctm
            .ok_or_else(|| invalid("CRTC CTM unavailable"))?;
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.session.powered_generation()?;
        verify_topology(&self.session, &self.pipeline)?;
        self.color.verify(&self.session, &self.pipeline)?;
        let mut bytes = matrix.map(ctm_bytes);
        let candidate =
            OwnedCtmValue::from_bytes(&self.session, bytes.as_mut().map(|b| b.as_mut_slice()))?;
        let mut request = AtomicRequest::new();
        request.set_crtc(self.pipeline.crtc, property, candidate.value())?;
        let revision = super::color::managed_crtc_ctm_revision()
            .ok_or_else(|| invalid("unstable color revision"))?;
        super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission::test_only(request.clone()),
            AtomicKmsErrorKind::TestOnlyRejected,
            "modern common CTM TEST_ONLY",
        )?;
        if super::color::managed_crtc_ctm_revision() != Some(revision) {
            return Err(invalid("common CTM revision changed"));
        }
        super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission {
                request,
                flags: AtomicCommitFlags::blocking_update(),
                user_data: 0,
            },
            AtomicKmsErrorKind::FlipRejected,
            "modern common CTM update",
        )?;
        super::color::set_managed_crtc_ctm(candidate.blob);
        *self
            .session
            .common_ctm
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(candidate);
        Ok(())
    }

    fn append_inherited_ctm(&self, request: &mut AtomicRequest) -> Result<(), AtomicKmsError> {
        if self
            .session
            .common_ctm
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
        {
            let property = self
                .pipeline
                .crtc_props
                .ctm
                .ok_or_else(|| invalid("missing inherited CTM property"))?;
            let original = self
                .baseline
                .ctm
                .as_ref()
                .ok_or_else(|| invalid("missing inherited CTM copy"))?;
            request.set_crtc(self.pipeline.crtc, property, original.value())?;
        }
        Ok(())
    }

    pub fn phase(&self) -> ModernColorPhase {
        self.phase
    }
    pub fn cache(&self) -> ColorProgramCache<OwnedColorBlobIo> {
        self.session.cache()
    }
    pub fn discover_pipeline(
        &self,
    ) -> Result<super::color_pipeline::PlaneColorPipelines, AtomicKmsError> {
        self.session.discover_pipeline(self.pipeline.plane)
    }
    pub fn executor(&mut self) -> Result<ModernPrimaryExecutor, AtomicKmsError> {
        if self.phase != ModernColorPhase::Active {
            return Err(invalid("modern lifecycle is not active"));
        }
        if Arc::get_mut(&mut self.session).is_none() {
            return Err(invalid("modern session already has an executor"));
        }
        ModernPrimaryExecutor::from_lifecycle(
            Arc::clone(&self.session),
            self.pipeline.clone(),
            self.output,
            self.last_epoch,
        )
    }
    fn begin_boundary(&mut self) -> Result<(), AtomicKmsError> {
        if self.phase == ModernColorPhase::Finished {
            return Err(invalid("modern session already finished"));
        }
        let session = Arc::get_mut(&mut self.session)
            .ok_or_else(|| invalid("modern executor must be quiesced and released"))?;
        session.active_output = None;
        self.phase = ModernColorPhase::RecoveryRequired;
        Ok(())
    }

    /// Diagnostic qualification only. Test the inherited identity snapshot
    /// without committing or requesting DRM master. Success does not
    /// authorize a later submission or establish a recovery boundary.
    pub fn qualify_inherited_identity(&self) -> Result<(), AtomicKmsError> {
        if self.phase != ModernColorPhase::Prepared {
            return Err(invalid("inherited qualification requires prepared session"));
        }
        verify_topology(&self.session, &self.pipeline)?;
        self.color.verify(&self.session, &self.pipeline)?;
        let submission = AtomicSubmission {
            request: self.restore_base()?,
            flags: AtomicCommitFlags::initial_test(),
            user_data: 0,
        };
        super::submit_atomic(
            self.session.fd(),
            &submission,
            AtomicKmsErrorKind::TestOnlyRejected,
            "isolated modern identity qualification",
        )
    }

    /// Call only after admission stopped and the worker joined. This
    /// is a software revocation, NOT a display boundary or release proof.
    /// The caller retains all submitted/presented resources until a
    /// successful recovery modeset or finish. No ioctl on a revoked FD.
    pub fn suspend_authority(&mut self) -> Result<(), AtomicKmsError> {
        self.begin_boundary()
    }

    /// Resolve the recovery framebuffer on the owned modern FD before
    /// constructing its new-epoch identity request.
    pub fn recovery_scope(
        &self,
        framebuffer: FramebufferId,
        epoch: u64,
    ) -> Result<ColorProgramScope, AtomicKmsError> {
        if self.phase == ModernColorPhase::Finished || epoch <= self.last_epoch {
            return Err(invalid("invalid modern recovery epoch"));
        }
        let info =
            super::color_executor::read_framebuffer_metadata(self.session.fd(), framebuffer)?;
        Ok(ColorProgramScope {
            output: self.output,
            epoch,
            crtc: self.pipeline.crtc.get(),
            plane: self.pipeline.plane,
            role: AtomicPlaneRole::Primary,
            fourcc: info.pixel_format,
            modifier: info.modifier[0],
            revision: super::color::managed_crtc_ctm_revision()
                .ok_or_else(|| invalid("unstable color revision"))?,
        })
    }

    /// Initial modeset and recovery use the same identity bundle. Recovery
    /// requires a new output epoch, so earlier receipts cannot authorize it.
    pub fn modeset_identity(
        &mut self,
        frame: ModernModesetFrame<'_>,
    ) -> Result<ModernColorBoundary, AtomicKmsError> {
        let scope = frame.scope;
        let p = &self.pipeline;
        if scope.output != self.output
            || scope.epoch <= self.last_epoch
            || scope.crtc != p.crtc.get()
            || scope.plane != p.plane
            || scope.role != AtomicPlaneRole::Primary
            || super::color::managed_crtc_ctm_revision() != Some(scope.revision)
        {
            return Err(invalid("modern modeset scope mismatch"));
        }
        // No executor may retain the session. Preparation failures must
        // not revoke an otherwise valid old output epoch.
        if self.phase == ModernColorPhase::Finished || Arc::get_mut(&mut self.session).is_none() {
            return Err(invalid("modern modeset requires exclusive live lifecycle"));
        }
        let p = &self.pipeline;
        verify_topology(&self.session, p)?;
        self.color.verify(&self.session, p)?;
        advertised_mode(&self.session, p.connector, frame.mode)?;
        let sink = read_sink_edid(&self.session, p.connector)?;
        if self.sink_edid != sink {
            return Err(invalid("modern modeset sink changed"));
        }
        let geometry = AtomicPlaneGeometry::fullscreen(
            u32::from(frame.mode.hdisplay),
            u32::from(frame.mode.vdisplay),
        )?;
        verify_framebuffer_metadata(self.session.fd(), frame.framebuffer, scope, geometry)?;
        let mode = OwnedModeBlob::from_mode(&self.session, frame.mode)?;
        let request = self.build_identity_modeset(frame, mode.id, geometry)?;
        let test = AtomicSubmission {
            request: request.clone(),
            flags: AtomicCommitFlags::initial_test(),
            user_data: 0,
        };
        super::submit_atomic(
            self.session.fd(),
            &test,
            AtomicKmsErrorKind::TestOnlyRejected,
            "modern identity modeset TEST_ONLY",
        )?;

        // Revalidate the cold-path facts before revoking old authority.
        // If the real commit fails, the lifecycle remains RecoveryRequired
        // and the caller must retain both generations of framebuffer owners.
        verify_topology(&self.session, p)?;
        self.color.verify(&self.session, p)?;
        advertised_mode(&self.session, p.connector, frame.mode)?;
        verify_framebuffer_metadata(self.session.fd(), frame.framebuffer, scope, geometry)?;
        if self.sink_edid != read_sink_edid(&self.session, p.connector)?
            || super::color::managed_crtc_ctm_revision() != Some(scope.revision)
            || self.build_identity_modeset(frame, mode.id, geometry)? != request
        {
            return Err(invalid("modern modeset candidate changed after TEST_ONLY"));
        }
        self.begin_boundary()?;
        super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission {
                request,
                flags: AtomicCommitFlags::initial_real(),
                user_data: 0,
            },
            AtomicKmsErrorKind::InitialCommitRejected,
            "modern identity modeset commit",
        )?;
        Arc::get_mut(&mut self.session)
            .expect("exclusive lifecycle session")
            .active_output = Some(ActiveColorOutput {
            output: self.output,
            epoch: scope.epoch,
            connector: self.pipeline.connector,
            crtc: self.pipeline.crtc,
            plane: self.pipeline.plane,
            color: self.color,
        });
        self.session.reset_accepted_roots();
        *self.session.power.lock().unwrap_or_else(|p| p.into_inner()) = Default::default();
        self.last_epoch = scope.epoch;
        self.phase = ModernColorPhase::Active;
        let mut planes = smallvec::SmallVec::new();
        planes.push(self.pipeline.plane);
        planes.extend(self.pipeline.overlay_planes.iter().map(|p| p.plane_id));
        Ok(ModernColorBoundary {
            session: Arc::clone(self.session.identity()),
            output: self.output,
            crtc: self.pipeline.crtc.get(),
            epoch: scope.epoch,
            planes,
        })
    }

    fn build_identity_modeset(
        &self,
        frame: ModernModesetFrame<'_>,
        mode_id: BlobId,
        geometry: AtomicPlaneGeometry,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        let p = &self.pipeline;
        let mut base = AtomicRequest::initial_modeset_for_pipeline(
            p,
            mode_id,
            frame.framebuffer,
            geometry,
            frame.cursor,
        )?;
        if let Some(rotation) = p.plane_props.rotation {
            base.set_plane(p.plane, rotation, u64::from(drm_sys::DRM_MODE_ROTATE_0))?;
        }
        if let Some(fence) = frame.input_fence {
            base.set_initial_input_fence(p, fence.as_raw_fd())?;
        } else {
            base.set_test_input_fence_none(p)?;
        }
        detach_active_overlays(&self.session, p, &mut base)?;
        self.session.prepare_identity(&base)
    }

    fn restore_base(&self) -> Result<AtomicRequest, AtomicKmsError> {
        let p = &self.pipeline;
        let mut base = self.baseline.snapshot.restore_request(p)?;
        if let (Some(property), Some(value)) = (p.plane_props.rotation, self.baseline.rotation) {
            base.set_plane(p.plane, property, value)?;
        }
        if let Some(cursor) = &p.cursor_plane
            && let (Some(property), Some(value)) =
                (cursor.property_ids.rotation, self.baseline.cursor_rotation)
        {
            base.set_cursor_plane(
                PlaneId::new(cursor.plane_id).ok_or_else(|| invalid("invalid cursor plane"))?,
                property,
                value,
            )?;
        }
        base.set_test_input_fence_none(p)?;
        detach_active_overlays(&self.session, p, &mut base)?;
        self.append_inherited_ctm(&mut base)?;
        self.session.prepare_identity(&base)
    }

    /// Validate teardown ownership before a blocking safe-disable. The
    /// check alone never grants permission to drop anything.
    pub fn owns_batch(&self, batch: &super::color_session::OwnedColorBatch) -> bool {
        batch.changes().iter().all(|change| {
            let transition = &change.transition;
            transition.belongs_to(self.session.identity())
                && [
                    super::color_transaction::ColorTransitionKind::Apply,
                    super::color_transaction::ColorTransitionKind::Restore,
                ]
                .into_iter()
                .all(|kind| {
                    let scope = transition.scope_for(kind);
                    scope.output == self.output
                        && scope.crtc == self.pipeline.crtc.get()
                        && scope.epoch <= self.last_epoch
                        && match scope.role {
                            AtomicPlaneRole::Primary => scope.plane == self.pipeline.plane,
                            AtomicPlaneRole::Overlay => self
                                .pipeline
                                .overlay_planes
                                .iter()
                                .any(|p| p.plane_id == scope.plane),
                            AtomicPlaneRole::Cursor => false,
                        }
                })
        })
    }

    /// A successful return establishes a blocking display boundary. On
    /// failure keep session and buffer owners and retry explicitly.
    pub fn finish(
        &mut self,
        policy: ModernRestorePolicy,
    ) -> Result<RestorationOutcome, AtomicKmsError> {
        if self.phase == ModernColorPhase::Finished {
            return Ok(RestorationOutcome::AlreadyRestored);
        }
        if self.phase == ModernColorPhase::Prepared {
            self.begin_boundary()?;
            self.phase = ModernColorPhase::Finished;
            return Ok(RestorationOutcome::AlreadyRestored);
        }
        self.begin_boundary()?;
        verify_topology(&self.session, &self.pipeline)?;
        self.color.verify(&self.session, &self.pipeline)?;
        let revision = super::color::managed_crtc_ctm_revision()
            .ok_or_else(|| invalid("unstable color revision"))?;
        let submit = |request| {
            paired_submit(request, |submission, kind| {
                if super::color::managed_crtc_ctm_revision() != Some(revision) {
                    return Err(invalid("modern restore color revision changed"));
                }
                self.color.verify(&self.session, &self.pipeline)?;
                super::submit_atomic(
                    self.session.fd(),
                    submission,
                    kind,
                    "modern color restore boundary",
                )
            })
        };
        let disable = || {
            let mut pipeline = self.pipeline.clone();
            let active = active_overlays(&self.session, &pipeline)?;
            pipeline
                .overlay_planes
                .retain(|p| active.contains(&p.plane_id));
            let mut base = AtomicRequest::safe_disable(&pipeline)?;
            self.append_inherited_ctm(&mut base)?;
            self.session.prepare_identity(&base)
        };
        let outcome = match policy {
            ModernRestorePolicy::RestoreRetainedInherited => {
                restore_or_disable(self.restore_base()?, disable, submit)?
            }
            ModernRestorePolicy::SafeDisable => {
                submit(disable()?)?;
                RestorationOutcome::SafeDisable
            }
        };
        if self
            .session
            .common_ctm
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .is_some()
        {
            // The restored kernel state holds its own blob reference. Do
            // not publish a copied inherited ID as a managed transform.
            super::color::clear_managed_crtc_ctm();
        }
        self.session.reset_accepted_roots();
        self.phase = ModernColorPhase::Finished;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PlanePropertyId, PropertyId};
    use super::*;
    fn request(value: u64) -> AtomicRequest {
        let mut request = AtomicRequest::new();
        request
            .set_plane(
                PlaneId::new(65).unwrap(),
                PlanePropertyId(PropertyId::new(90).unwrap()),
                value,
            )
            .unwrap();
        request
    }

    #[test]
    fn color_lifecycle_exact_timing_and_sink_revalidation() {
        let a = drm_sys::drm_mode_modeinfo {
            clock: 148500,
            hdisplay: 1920,
            hsync_start: 2008,
            hsync_end: 2052,
            htotal: 2200,
            vdisplay: 1080,
            vsync_start: 1084,
            vsync_end: 1089,
            vtotal: 1125,
            vrefresh: 60,
            ..Default::default()
        };
        let mut b = a;
        b.type_ = drm_sys::DRM_MODE_TYPE_PREFERRED;
        b.name[0] = b'X' as _;
        assert!(same_timing(&a, &b));
        b.clock += 1;
        assert!(!same_timing(&a, &b));
        b = a;
        b.htotal += 1;
        assert!(!same_timing(&a, &b));
        b = a;
        b.flags ^= 1;
        assert!(!same_timing(&a, &b));
        assert!(same_known_sink(Some(&[1, 2]), Some(&[1, 2])));
        assert!(!same_known_sink(Some(&[1, 2]), Some(&[1, 3])));
        assert!(!same_known_sink(None, None));
        assert!(!same_known_sink(Some(&[]), Some(&[])));
    }

    #[test]
    fn color_lifecycle_dpms_generation_only_advances_on_success() {
        let mut power = ModernPowerState::default();
        assert_eq!(power.powered_generation().unwrap(), 0);
        assert!(power.prepare(true, 1, 42).is_err());
        assert!(power.prepare(false, 1, 0).is_err());
        let off = power.prepare(false, 1, 42).unwrap();
        // TEST_ONLY or failed real submission cannot change state.
        assert_eq!(power.powered_generation().unwrap(), 0);
        power.complete(false, 42, off);
        assert!(power.powered_generation().is_err());
        assert!(power.prepare(true, 0, 43).is_err());
        assert!(power.prepare(true, 1, 42).is_err());
        assert!(power.prepare(false, 0, 42).is_err());
        let on = power.prepare(true, 0, 42).unwrap();
        assert!(power.powered_generation().is_err());
        power.complete(true, 42, on);
        assert_eq!(power.powered_generation().unwrap(), 2);
    }

    #[test]
    fn color_lifecycle_ctm_serialization_preserves_sign_magnitude() {
        let words = [
            0,
            1,
            1 << 32,
            1 << 63,
            (1 << 63) | (1 << 32),
            u64::MAX,
            5,
            6,
            7,
        ];
        let bytes = ctm_bytes(words);
        assert_eq!(bytes.len(), 72);
        for (chunk, expected) in bytes.chunks_exact(8).zip(words) {
            assert_eq!(u64::from_ne_bytes(chunk.try_into().unwrap()), expected);
        }
    }

    #[test]
    fn color_lifecycle_boundary_requires_same_session_older_epoch_and_owned_plane() {
        let session = Arc::new(());
        let plane = PlaneId::new(65).unwrap();
        let output = OutputId::from_raw(1).unwrap();
        let proof = ModernColorBoundary {
            session: session.clone(),
            output,
            crtc: 42,
            epoch: 3,
            planes: smallvec::smallvec![plane],
        };
        let scope = ColorProgramScope {
            output,
            epoch: 2,
            crtc: 42,
            plane,
            role: AtomicPlaneRole::Primary,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 0,
        };
        assert!(proof.covers_scope(&session, scope));
        assert!(!proof.covers_scope(&Arc::new(()), scope));
        assert!(!proof.covers_scope(&session, ColorProgramScope { epoch: 3, ..scope }));
        assert!(!proof.covers_scope(&session, ColorProgramScope { epoch: 4, ..scope }));
        assert!(!proof.covers_scope(&session, ColorProgramScope { crtc: 43, ..scope }));
        assert!(!proof.covers_scope(
            &session,
            ColorProgramScope {
                output: OutputId::from_raw(2).unwrap(),
                ..scope
            }
        ));
        assert!(!proof.covers_scope(
            &session,
            ColorProgramScope {
                plane: PlaneId::new(66).unwrap(),
                ..scope
            }
        ));
        assert!(!proof.covers_scope(
            &session,
            ColorProgramScope {
                role: AtomicPlaneRole::Cursor,
                ..scope
            }
        ));
    }

    #[test]
    fn color_lifecycle_paired_boundary_uses_identical_assignments_and_no_pageflip_event() {
        let mut seen = Vec::new();
        paired_submit(request(7), |s, k| {
            seen.push((s.clone(), k));
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].0.request, seen[1].0.request);
        assert!(seen[0].0.flags.contains_test_only());
        assert!(!seen[1].0.flags.contains_test_only());
        for (s, _) in &seen {
            assert!(s.flags.contains_allow_modeset());
            assert!(!s.flags.contains_nonblock() && !s.flags.contains_pageflip_event());
            assert_eq!(s.user_data, 0);
        }
        let mut calls = 0;
        let error = paired_submit(request(0), |_, _| {
            calls += 1;
            Err(AtomicKmsError::new(
                AtomicKmsErrorKind::TestOnlyRejected,
                "rejected",
            ))
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(error.kind, AtomicKmsErrorKind::TestOnlyRejected);
    }

    #[test]
    fn color_lifecycle_restore_fallback_is_explicit_and_preserves_busy_or_device_loss() {
        let mut seen = Vec::new();
        let result = restore_or_disable(
            request(7),
            || Ok(request(0)),
            |r| {
                seen.push(r.serialize().values[0]);
                if seen.len() == 1 {
                    Err(
                        AtomicKmsError::new(AtomicKmsErrorKind::TestOnlyRejected, "old FB absent")
                            .with_errno(Some(libc::ENOENT)),
                    )
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(result, RestorationOutcome::SafeDisable);
        assert_eq!(seen, vec![7, 0]);
        for kind in [
            AtomicKmsErrorKind::Busy,
            AtomicKmsErrorKind::PermissionOrSession,
            AtomicKmsErrorKind::DeviceLost,
            AtomicKmsErrorKind::InvalidPolicy,
        ] {
            let error = restore_or_disable(
                request(7),
                || panic!("unsafe fallback"),
                |_| Err(AtomicKmsError::new(kind, "cannot restore").with_errno(Some(libc::EINVAL))),
            )
            .unwrap_err();
            assert_eq!(error.kind, kind);
        }
        assert_eq!(
            restore_or_disable(request(7), || panic!("unnecessary fallback"), |_| Ok(())).unwrap(),
            RestorationOutcome::Exact
        );
    }

    #[test]
    fn color_lifecycle_real_inventory_and_restore_build_without_commit() {
        use super::super::color_pipeline::PlaneColorPipelines;
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let connector = ConnectorId::new(
            std::env::var("TYPHON_TEST_COLOR_CONNECTOR")
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
        let crtc = CrtcId::new(
            std::env::var("TYPHON_TEST_COLOR_CRTC")
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
        let file = PlaneColorPipelines::open_probe_file(std::path::Path::new(&path)).unwrap();
        let output = OutputId::from_raw(1).unwrap();
        let mut lifecycle = ModernColorLifecycle::discover(
            file.into(),
            connector,
            crtc,
            u32::from_le_bytes(*b"XR24"),
            output,
        )
        .unwrap();
        assert_eq!(lifecycle.phase(), ModernColorPhase::Prepared);
        assert!(lifecycle.executor().is_err());
        assert!(lifecycle.commit_common_ctm(None).is_err());
        assert!(lifecycle.set_display_power(false, false).is_err());

        if let Some(id) = lifecycle.color.ctm.filter(|id| *id != 0) {
            let copy = lifecycle.baseline.ctm.as_ref().unwrap().blob.unwrap();
            assert_eq!(
                super::super::property_blob(lifecycle.session.fd(), id as u32).unwrap(),
                super::super::property_blob(lifecycle.session.fd(), copy.get()).unwrap()
            );
        }
        if std::env::var_os("TYPHON_TEST_COLOR_QUALIFY").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            match lifecycle.qualify_inherited_identity() {
                Ok(()) => {
                    eprintln!("physical inherited identity TEST_ONLY accepted; no real commit")
                }
                Err(error) if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
                    eprintln!(
                        "physical inherited identity TEST_ONLY blocked by DRM master: {error}"
                    )
                }
                Err(error) => panic!("unexpected physical qualification error: {error}"),
            }
            assert_eq!(lifecycle.phase(), ModernColorPhase::Prepared);
        }
        let pin = Arc::clone(&lifecycle.session);
        assert!(lifecycle.begin_boundary().is_err());
        assert_eq!(lifecycle.phase(), ModernColorPhase::Prepared);
        drop(pin);
        let pipeline = &lifecycle.pipeline;
        let props = super::super::object_properties(
            lifecycle.session.fd(),
            crtc.get(),
            drm_sys::DRM_MODE_OBJECT_CRTC,
        )
        .unwrap();
        let mode = value(&props, "MODE_ID").unwrap();
        let off = power_request(pipeline, false, false, mode).unwrap();
        let on = power_request(pipeline, true, false, mode).unwrap();
        let retry = power_request(pipeline, true, true, mode).unwrap();
        for (request, count) in [(&off, 1), (&on, 1), (&retry, 3)] {
            assert_eq!(request.assignment_count(), count);
            assert_eq!(request.plane_writes().count(), 0);
            assert!(!request.touches_object_kind(super::super::DrmObjectKind::ColorOp));
        }
        assert_eq!(off.serialize().values.as_slice(), &[0]);
        assert_eq!(on.serialize().values.as_slice(), &[1]);
        assert!(power_request(pipeline, false, true, mode).is_err());
        assert!(power_request(pipeline, true, false, 0).is_err());
        eprintln!(
            "modern DPMS requests prepared on real CRTC: ACTIVE-only and exact mode reassert; no ioctl submission"
        );
        let selector = pipeline.plane_props.color_pipeline.unwrap().0.get();
        let restore = lifecycle.restore_base().unwrap();
        assert!(
            restore
                .plane_writes()
                .any(|(plane, _, prop, value)| plane == pipeline.plane
                    && prop == selector
                    && value == 0)
        );
        assert!(!restore.touches_object_kind(super::super::DrmObjectKind::ColorOp));
        for overlay in &pipeline.overlay_planes {
            let mut base = AtomicRequest::new();
            base.append_overlay_disable(overlay).unwrap();
            let bundle = lifecycle.session.prepare_identity(&base).unwrap();
            assert!(
                bundle
                    .plane_writes()
                    .all(|(id, role, _, _)| id == overlay.plane_id
                        && role == AtomicPlaneRole::Overlay)
            );
            if let Some(selector) = overlay.property_ids.color_pipeline {
                assert!(
                    bundle
                        .plane_writes()
                        .any(|(_, _, prop, value)| prop == selector.0.get() && value == 0)
                );
            }
        }
        eprintln!(
            "{} initially unbound overlay planes admitted",
            pipeline.overlay_planes.len()
        );

        let mode = drm_ffi::mode::get_crtc(lifecycle.session.fd(), crtc.get())
            .unwrap()
            .mode;
        advertised_mode(&lifecycle.session, connector, &mode).unwrap();
        verify_retained_output(&lifecycle.session, pipeline, &mode).unwrap();
        let mut bad = mode;
        bad.clock = bad.clock.saturating_add(1);
        assert!(advertised_mode(&lifecycle.session, connector, &bad).is_err());
        assert!(same_known_sink(
            lifecycle.sink_edid.as_deref(),
            read_sink_edid(&lifecycle.session, connector)
                .unwrap()
                .as_deref()
        ));
        eprintln!("exact current timing and sink EDID revalidated; altered timing rejected");

        let scope = ColorProgramScope {
            output,
            epoch: 1,
            crtc: crtc.get(),
            plane: pipeline.plane,
            role: AtomicPlaneRole::Primary,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: super::super::color::managed_crtc_ctm_revision().unwrap(),
        };
        let mode_blob = OwnedModeBlob::from_mode(&lifecycle.session, &mode).unwrap();
        let frame = ModernModesetFrame {
            scope,
            mode: &mode,
            framebuffer: FramebufferId::new(1).unwrap(),
            cursor: None,
            input_fence: None,
        };
        let request = lifecycle
            .build_identity_modeset(
                frame,
                mode_blob.id,
                AtomicPlaneGeometry::fullscreen(u32::from(mode.hdisplay), u32::from(mode.vdisplay))
                    .unwrap(),
            )
            .unwrap();
        assert!(
            request
                .plane_writes()
                .any(|(plane, _, prop, value)| plane == pipeline.plane
                    && prop == selector
                    && value == 0)
        );
        let serialized = request.serialize();
        for property in [
            pipeline.crtc_props.ctm,
            pipeline.crtc_props.gamma_lut,
            pipeline.crtc_props.degamma_lut,
        ]
        .into_iter()
        .flatten()
        {
            assert!(!serialized.properties.contains(&property.0.get()));
        }
        eprintln!(
            "plane {}: inherited color baseline {:?}; mode blob copied; initial/restore prepared; no atomic ioctl",
            pipeline.plane.get(),
            lifecycle.color
        );
        assert_eq!(
            lifecycle.finish(ModernRestorePolicy::SafeDisable).unwrap(),
            RestorationOutcome::AlreadyRestored
        );
        assert_eq!(lifecycle.phase(), ModernColorPhase::Finished);
        assert!(lifecycle.executor().is_err());
        assert!(lifecycle.suspend_authority().is_err());
    }
}
