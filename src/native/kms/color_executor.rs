//! Experimental synchronous primary color executor.
//! No session capability activation, modeset or implicit color recovery.
//! Callers must own the active DRM session, framebuffer/fence leases and
//! output color contract through the matching physical pageflip.
use super::color_session::{OwnedColorBatch, OwnedModernColorSession};
use super::color_transaction::{ColorProgramScope, ColorTransitionKind};
use super::{
    AtomicCursorVisualState, AtomicDiscovery, AtomicFlipSubmission, AtomicKmsError,
    AtomicKmsErrorKind, AtomicPipelineProperties, AtomicPlaneGeometry, AtomicPlaneRole,
    AtomicRequest, AtomicSubmission, ConnectorId, CrtcId, FramebufferId, PageFlipToken,
};
use crate::compositor::{DrmContentType, OutputPresentationMode};
use std::{
    os::fd::{AsRawFd, BorrowedFd},
    sync::Arc,
};

fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

#[derive(Clone, Copy)]
pub struct ModernPrimaryRequest<'a> {
    pub framebuffer: FramebufferId,
    pub token: PageFlipToken,
    pub geometry: AtomicPlaneGeometry,
    pub cursor: Option<&'a AtomicCursorVisualState>,
    pub touch_cursor: bool,
    pub overlays: &'a [super::AtomicOverlayUpdate],
    pub input_fence: Option<BorrowedFd<'a>>,
    pub cursor_input_fence: Option<BorrowedFd<'a>>,
    pub request_out_fence: bool,
    pub content_type: DrmContentType,
    pub scope: ColorProgramScope,
    pub kind: ColorTransitionKind,
}

/// A non-cloneable successful TEST_ONLY receipt. Bound to the exact
/// session, transition and serialized base assignments. It is consumed by
/// success or non-busy failure; Busy requires another complete TEST_ONLY.
#[derive(Default)]
struct QualificationUse {
    retry: bool,
    consumed: bool,
}
impl QualificationUse {
    fn begin(&mut self) -> Result<bool, AtomicKmsError> {
        if self.consumed {
            return Err(invalid("modern color qualification already consumed"));
        }
        self.consumed = true;
        Ok(self.retry)
    }
    fn complete(&mut self, result: &Result<(), AtomicKmsError>) {
        if result
            .as_ref()
            .err()
            .is_some_and(|error| error.kind == AtomicKmsErrorKind::Busy)
        {
            self.retry = true;
            self.consumed = false;
        }
    }
}

pub struct ModernPrimaryQualification {
    session: Arc<()>,
    transition: Option<Arc<OwnedColorBatch>>,
    request: AtomicRequest,
    token: PageFlipToken,
    scope: ColorProgramScope,
    kind: ColorTransitionKind,
    out_fence: bool,
    power_generation: u64,
    usage: QualificationUse,
}

/// A cursor-only update must not acquire authority to change primary color.
#[derive(Clone, Copy)]
pub struct ModernCursorRequest<'a> {
    pub output: crate::core::OutputId,
    pub epoch: u64,
    pub crtc: u32,
    pub token: PageFlipToken,
    pub cursor: Option<&'a AtomicCursorVisualState>,
    pub cursor_input_fence: Option<BorrowedFd<'a>>,
}

pub struct ModernCursorQualification {
    session: Arc<()>,
    request: AtomicRequest,
    token: PageFlipToken,
    output: crate::core::OutputId,
    epoch: u64,
    crtc: u32,
    revision: u64,
    power_generation: u64,
    usage: QualificationUse,
}

pub struct ModernPrimaryExecutor {
    session: Arc<OwnedModernColorSession>,
    pipeline: AtomicPipelineProperties,
    output: crate::core::OutputId,
    epoch: u64,
}

fn metadata_matches(
    info: &drm_sys::drm_mode_fb_cmd2,
    scope: ColorProgramScope,
    geometry: AtomicPlaneGeometry,
) -> bool {
    // Do not infer a linear modifier when GETFB2 says modifiers are absent.
    let rgb = [
        *b"XR24", *b"AR24", *b"XB24", *b"AB24", *b"XR30", *b"AR30", *b"XB30", *b"AB30",
    ];
    rgb.iter()
        .any(|fourcc| u32::from_le_bytes(*fourcc) == scope.fourcc)
        && info.flags & drm_sys::DRM_MODE_FB_MODIFIERS != 0
        && info.pixel_format == scope.fourcc
        && info.pitches[0] != 0
        && info.modifier[0] == scope.modifier
        && geometry.src_w != 0
        && geometry.src_h != 0
        && geometry
            .src_x
            .checked_add(geometry.src_w)
            .is_some_and(|end| end <= u64::from(info.width) << 16)
        && geometry
            .src_y
            .checked_add(geometry.src_h)
            .is_some_and(|end| end <= u64::from(info.height) << 16)
}

fn unique_handles(handles: [u32; 4]) -> impl Iterator<Item = u32> {
    handles
        .into_iter()
        .enumerate()
        .filter_map(move |(i, handle)| {
            (handle != 0 && !handles[..i].contains(&handle)).then_some(handle)
        })
}

pub(super) fn read_framebuffer_metadata(
    fd: BorrowedFd<'_>,
    framebuffer: FramebufferId,
) -> Result<drm_sys::drm_mode_fb_cmd2, AtomicKmsError> {
    let info = drm_ffi::mode::get_framebuffer2(fd, framebuffer.get()).map_err(|e| {
        AtomicKmsError::new(
            AtomicKmsErrorKind::Io,
            format!("modern framebuffer metadata: {e}"),
        )
        .with_errno(e.raw_os_error())
    })?;
    // GETFB2 returns fresh handles, possibly repeated for multiple
    // planes sharing storage. Close each unique handle even on mismatch.
    let mut close_error = None;
    for handle in unique_handles(info.handles) {
        if let Err(e) = drm_ffi::gem::close(fd, handle) {
            close_error.get_or_insert(e);
        }
    }
    if let Some(e) = close_error {
        return Err(AtomicKmsError::new(
            AtomicKmsErrorKind::Io,
            format!("close GETFB2 handle: {e}"),
        )
        .with_errno(e.raw_os_error()));
    }
    Ok(info)
}

pub(super) fn verify_framebuffer_metadata(
    fd: BorrowedFd<'_>,
    framebuffer: FramebufferId,
    scope: ColorProgramScope,
    geometry: AtomicPlaneGeometry,
) -> Result<(), AtomicKmsError> {
    let info = read_framebuffer_metadata(fd, framebuffer)?;
    if !metadata_matches(&info, scope, geometry) {
        return Err(invalid(
            "modern framebuffer format, modifier or source bounds mismatch",
        ));
    }
    Ok(())
}

/// Keep the cursor acquire in the serialized qualification, independently
/// of the primary fence. A disabled or untouched cursor cannot carry it.
pub(super) fn append_cursor_acquire(
    request: &mut AtomicRequest,
    pipeline: &AtomicPipelineProperties,
    touch_cursor: bool,
    cursor: Option<&AtomicCursorVisualState>,
    fence: Option<BorrowedFd<'_>>,
) -> Result<(), AtomicKmsError> {
    if let Some(fence) = fence {
        if !touch_cursor {
            return Err(invalid(
                "untouched modern cursor cannot carry an acquire fence",
            ));
        }
        request.set_cursor_input_fence(pipeline, cursor, fence.as_raw_fd())?;
    }
    Ok(())
}

fn same_transition_pin(a: Option<&Arc<OwnedColorBatch>>, b: Option<&Arc<OwnedColorBatch>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        _ => false,
    }
}

impl ModernPrimaryExecutor {
    /// Discover pipeline on the same owned, already configured file.
    /// No caller-provided foreign pipeline metadata or borrowed raw FD.
    pub fn discover(
        session: Arc<OwnedModernColorSession>,
        connector: ConnectorId,
        crtc: CrtcId,
        format: u32,
        output: crate::core::OutputId,
        epoch: u64,
    ) -> Result<Self, AtomicKmsError> {
        if epoch == 0 {
            return Err(invalid("invalid modern output epoch"));
        }
        let pipeline = AtomicDiscovery::discover(session.fd(), connector, crtc, format)?.pipeline;
        if pipeline.plane_props.color_pipeline.is_none() || pipeline.primary_scaling.is_some() {
            return Err(invalid(
                "modern primary pipeline unavailable or virtual scaling active",
            ));
        }
        Ok(Self {
            session,
            pipeline,
            output,
            epoch,
        })
    }

    pub(super) fn from_lifecycle(
        session: Arc<OwnedModernColorSession>,
        pipeline: AtomicPipelineProperties,
        output: crate::core::OutputId,
        epoch: u64,
    ) -> Result<Self, AtomicKmsError> {
        if !session.active_output.is_some_and(|active| {
            active.output == output
                && active.epoch == epoch
                && active.connector == pipeline.connector
                && active.crtc == pipeline.crtc
                && active.plane == pipeline.plane
        }) {
            return Err(invalid("modern executor lacks active lifecycle"));
        }
        Ok(Self {
            session,
            pipeline,
            output,
            epoch,
        })
    }

    /// Ordinary full composed frames explicitly reset plane color, without
    /// manufacturing a transform pin or depending on a prior direct job.
    /// Resolve the actual FB metadata; never infer an implicit modifier.
    pub fn identity_scope_geometry(
        &self,
        framebuffer: FramebufferId,
        geometry: Option<AtomicPlaneGeometry>,
    ) -> Result<(ColorProgramScope, AtomicPlaneGeometry), AtomicKmsError> {
        let active = self
            .session
            .active_output
            .ok_or_else(|| invalid("modern session has no active lifecycle"))?;
        let info = read_framebuffer_metadata(self.session.fd(), framebuffer)?;
        let scope = ColorProgramScope {
            output: active.output,
            epoch: active.epoch,
            crtc: active.crtc.get(),
            plane: active.plane,
            role: AtomicPlaneRole::Primary,
            fourcc: info.pixel_format,
            modifier: info.modifier[0],
            revision: super::color::managed_crtc_ctm_revision()
                .ok_or_else(|| invalid("unstable color revision"))?,
        };
        let geometry = match geometry {
            Some(geometry) => geometry,
            None => AtomicPlaneGeometry::fullscreen(info.width, info.height)?,
        };
        if !metadata_matches(&info, scope, geometry) {
            return Err(invalid("ordinary modern framebuffer metadata mismatch"));
        }
        Ok((scope, geometry))
    }

    fn build_cursor(
        &self,
        args: ModernCursorRequest<'_>,
        revision: u64,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        let active = self
            .session
            .active_output
            .ok_or_else(|| invalid("modern session has no active lifecycle"))?;
        if active.output != self.output
            || active.epoch != self.epoch
            || active.connector != self.pipeline.connector
            || active.crtc != self.pipeline.crtc
            || active.plane != self.pipeline.plane
            || args.output != self.output
            || args.epoch != self.epoch
            || args.crtc != self.pipeline.crtc.get()
            || super::color::managed_crtc_ctm_revision() != Some(revision)
            || self.pipeline.cursor_plane.is_none()
        {
            return Err(invalid("modern cursor scope mismatch"));
        }
        super::color_lifecycle::verify_topology(&self.session, &self.pipeline)?;
        active.color.verify(&self.session, &self.pipeline)?;
        let crtc = drm_ffi::mode::get_crtc(self.session.fd(), args.crtc).map_err(|e| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::Io,
                format!("modern cursor CRTC query: {e}"),
            )
            .with_errno(e.raw_os_error())
        })?;
        if crtc.mode_valid == 0 {
            return Err(invalid("modern cursor requires active CRTC"));
        }
        self.cursor_request(args.cursor, args.cursor_input_fence)
    }

    fn cursor_request(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        fence: Option<BorrowedFd<'_>>,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        let mut base = AtomicRequest::cursor_only(&self.pipeline, cursor)?;
        append_cursor_acquire(&mut base, &self.pipeline, true, cursor, fence)?;
        // Cursor-only never writes CRTC presentation properties, primary
        // geometry, selector or colorops. Preserve the displayed transform.
        self.session.prepare_identity(&base)
    }

    pub fn test_cursor(
        &self,
        args: ModernCursorRequest<'_>,
    ) -> Result<ModernCursorQualification, AtomicKmsError> {
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let power_generation = self.session.powered_generation()?;
        let revision = super::color::managed_crtc_ctm_revision()
            .ok_or_else(|| invalid("unstable color revision"))?;
        let request = self.build_cursor(args, revision)?;
        if super::color::managed_crtc_ctm_revision() != Some(revision) {
            return Err(invalid("modern cursor color revision changed"));
        }
        super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission::test_only(request.clone()),
            AtomicKmsErrorKind::TestOnlyRejected,
            "modern cursor TEST_ONLY",
        )?;
        Ok(ModernCursorQualification {
            session: Arc::clone(self.session.identity()),
            request,
            token: args.token,
            output: args.output,
            epoch: args.epoch,
            crtc: args.crtc,
            revision,
            power_generation,
            usage: Default::default(),
        })
    }

    pub fn submit_cursor(
        &self,
        args: ModernCursorRequest<'_>,
        proof: &mut ModernCursorQualification,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let retry = proof.usage.begin()?;
        if self.session.powered_generation()? != proof.power_generation {
            return Err(invalid(
                "modern qualification crossed display power boundary",
            ));
        }

        if !Arc::ptr_eq(&proof.session, self.session.identity())
            || proof.token != args.token
            || proof.output != args.output
            || proof.epoch != args.epoch
            || proof.crtc != args.crtc
        {
            return Err(invalid("modern cursor qualification identity mismatch"));
        }
        let request = self.build_cursor(args, proof.revision)?;
        if request != proof.request {
            return Err(invalid("modern cursor request changed after TEST_ONLY"));
        }
        if retry {
            super::submit_atomic(
                self.session.fd(),
                &AtomicSubmission::test_only(request.clone()),
                AtomicKmsErrorKind::TestOnlyRejected,
                "modern cursor retry TEST_ONLY",
            )?;
        }
        if super::color::managed_crtc_ctm_revision() != Some(proof.revision) {
            return Err(invalid("modern cursor color revision changed"));
        }
        let result = super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission::page_flip(request, args.token),
            AtomicKmsErrorKind::FlipRejected,
            "modern cursor atomic update",
        );
        proof.usage.complete(&result);
        result.map(|()| AtomicFlipSubmission {
            out_fence: None,
            omitted_properties: 0,
        })
    }

    fn verify_live(&self, args: ModernPrimaryRequest<'_>) -> Result<(), AtomicKmsError> {
        let fd = self.session.fd();
        let active = self
            .session
            .active_output
            .ok_or_else(|| invalid("modern session has no active lifecycle"))?;
        if active.output != self.output
            || active.epoch != self.epoch
            || active.connector != self.pipeline.connector
            || active.crtc != self.pipeline.crtc
            || active.plane != self.pipeline.plane
            || args.scope.output != self.output
            || args.scope.epoch != self.epoch
            || args.scope.plane != self.pipeline.plane
            || args.scope.crtc != self.pipeline.crtc.get()
            || args.scope.role != AtomicPlaneRole::Primary
            || super::color::managed_crtc_ctm_revision() != Some(args.scope.revision)
        {
            return Err(invalid("modern primary scope or color revision mismatch"));
        }
        super::color_lifecycle::verify_topology(&self.session, &self.pipeline)?;
        active.color.verify(&self.session, &self.pipeline)?;
        let crtc = drm_ffi::mode::get_crtc(fd, args.scope.crtc).map_err(|e| {
            AtomicKmsError::new(AtomicKmsErrorKind::Io, format!("modern CRTC query: {e}"))
                .with_errno(e.raw_os_error())
        })?;
        if crtc.mode_valid == 0
            || args.geometry.crtc_x != 0
            || args.geometry.crtc_y != 0
            || args.geometry.crtc_w != u64::from(crtc.mode.hdisplay)
            || args.geometry.crtc_h != u64::from(crtc.mode.vdisplay)
        {
            return Err(invalid("modern primary must cover the active CRTC"));
        }
        verify_framebuffer_metadata(fd, args.framebuffer, args.scope, args.geometry)?;
        Ok(())
    }

    fn append_overlays(
        &self,
        args: ModernPrimaryRequest<'_>,
        batch: Option<&OwnedColorBatch>,
        base: &mut AtomicRequest,
    ) -> Result<(), AtomicKmsError> {
        if args.kind == ColorTransitionKind::Apply && !args.overlays.is_empty() {
            return Err(invalid("direct color primary cannot carry overlays"));
        }
        let active = super::color_lifecycle::active_overlays(&self.session, &self.pipeline)?;
        if active
            .iter()
            .any(|id| !args.overlays.iter().any(|update| update.plane_id() == *id))
        {
            return Err(invalid("primary update omits an active overlay"));
        }
        for update in args.overlays {
            let plane = self
                .pipeline
                .overlay_planes
                .iter()
                .find(|p| p.plane_id == update.plane_id())
                .ok_or_else(|| invalid("overlay not admitted to modern session"))?;
            if let super::AtomicOverlayUpdate::Attach {
                framebuffer,
                geometry,
                ..
            } = *update
            {
                let info = read_framebuffer_metadata(self.session.fd(), framebuffer)?;
                let scope = ColorProgramScope {
                    plane: plane.plane_id,
                    role: AtomicPlaneRole::Overlay,
                    fourcc: info.pixel_format,
                    modifier: info.modifier[0],
                    ..args.scope
                };
                if batch
                    .and_then(|b| {
                        b.changes()
                            .iter()
                            .find(|c| c.scope().plane == plane.plane_id)
                    })
                    .is_some_and(|c| c.scope() != scope)
                {
                    return Err(invalid(
                        "modern overlay program scope differs from actual framebuffer",
                    ));
                }
                if !metadata_matches(&info, scope, geometry)
                    || !plane.supports_geometry(scope.fourcc, scope.modifier, geometry)
                    || geometry
                        .crtc_x
                        .checked_add(geometry.crtc_w)
                        .is_none_or(|x| x > args.geometry.crtc_w)
                    || geometry
                        .crtc_y
                        .checked_add(geometry.crtc_h)
                        .is_none_or(|y| y > args.geometry.crtc_h)
                {
                    return Err(invalid("modern overlay RGB metadata or geometry mismatch"));
                }
            }
        }
        base.append_overlay_updates(&self.pipeline, args.overlays)
    }

    fn build(
        &self,
        args: ModernPrimaryRequest<'_>,
        transition: Option<&OwnedColorBatch>,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        self.verify_live(args)?;
        let p = &self.pipeline;
        let mut base = if args.touch_cursor {
            AtomicRequest::primary_flip_with_cursor(p, args.framebuffer, args.cursor)?
        } else {
            if args.cursor.is_some() {
                return Err(invalid("untouched cursor cannot carry a state"));
            }
            AtomicRequest::primary_flip(p.plane, p.plane_props.fb_id, args.framebuffer)?
        };
        append_cursor_acquire(
            &mut base,
            p,
            args.touch_cursor,
            args.cursor,
            args.cursor_input_fence,
        )?;
        base.set_primary_geometry(p, args.geometry)?;
        self.append_overlays(args, transition, &mut base)?;
        base.set_presentation_state_preserving_ctm(
            p,
            OutputPresentationMode::Vsync,
            args.content_type,
            None,
        )?;
        if let Some(fence) = args.input_fence {
            let property = p
                .plane_props
                .in_fence_fd
                .ok_or_else(|| invalid("modern input fence property missing"))?;
            base.set_plane(
                p.plane,
                property,
                u64::try_from(fence.as_raw_fd()).map_err(|_| invalid("negative input fence"))?,
            )?;
        } else {
            // Same explicit no-fence value in test and real request.
            base.set_test_input_fence_none(p)?;
        }
        if args.request_out_fence && p.crtc_props.out_fence_ptr.is_none() {
            return Err(invalid("modern out fence property missing"));
        }
        let request = match transition {
            Some(batch) => {
                let primary = batch.primary();
                if primary
                    .is_some_and(|change| change.scope() != args.scope || change.kind != args.kind)
                    || (args.kind == ColorTransitionKind::Apply && primary.is_none())
                    || batch.changes().iter().any(|change| {
                        let scope = change.scope();
                        (scope.output, scope.epoch, scope.crtc, scope.revision)
                            != (
                                args.scope.output,
                                args.scope.epoch,
                                args.scope.crtc,
                                args.scope.revision,
                            )
                            || (scope.role == AtomicPlaneRole::Overlay
                                && !args.overlays.iter().any(|update| {
                                    matches!(update, super::AtomicOverlayUpdate::Attach { .. })
                                        && update.plane_id() == scope.plane
                                }))
                    })
                {
                    return Err(invalid(
                        "modern color batch does not match primary or attached overlays",
                    ));
                }
                let changes: smallvec::SmallVec<[_; 8]> = batch
                    .changes()
                    .iter()
                    .map(|c| (c.transition.as_ref(), c.kind, c.scope()))
                    .collect();
                self.session.prepare_many(&base, &changes)?
            }
            None if args.kind == ColorTransitionKind::Restore => {
                self.session.prepare_identity(&base)?
            }
            None => return Err(invalid("color apply requires a program pin")),
        };
        self.verify_revision(args.scope)?;
        Ok(request)
    }

    fn verify_revision(&self, scope: ColorProgramScope) -> Result<(), AtomicKmsError> {
        if super::color::managed_crtc_ctm_revision() != Some(scope.revision) {
            return Err(invalid("modern color revision changed"));
        }
        Ok(())
    }

    fn test_request(
        &self,
        request: &AtomicRequest,
        scope: ColorProgramScope,
    ) -> Result<(), AtomicKmsError> {
        self.verify_revision(scope)?;
        super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission::test_only(request.clone()),
            AtomicKmsErrorKind::TestOnlyRejected,
            "modern primary combined TEST_ONLY",
        )
    }

    pub fn test_primary(
        &self,
        args: ModernPrimaryRequest<'_>,
        transition: Option<Arc<OwnedColorBatch>>,
    ) -> Result<ModernPrimaryQualification, AtomicKmsError> {
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let power_generation = self.session.powered_generation()?;
        let request = self.build(args, transition.as_deref())?;
        self.test_request(&request, args.scope)?;
        Ok(ModernPrimaryQualification {
            session: Arc::clone(self.session.identity()),
            transition,
            request,
            token: args.token,
            scope: args.scope,
            kind: args.kind,
            out_fence: args.request_out_fence,
            power_generation,
            usage: QualificationUse::default(),
        })
    }

    /// Same frozen assignments, except OUT_FENCE_PTR is request-local and
    /// only added for real commit. Both use the actual input-fence value.
    /// Caller retains the job's framebuffer, input-fence and program pins.
    pub fn submit_primary(
        &self,
        args: ModernPrimaryRequest<'_>,
        transition: Option<&Arc<OwnedColorBatch>>,
        proof: &mut ModernPrimaryQualification,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        let _gate = self
            .session
            .commit_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let retry = proof.usage.begin()?;
        if self.session.powered_generation()? != proof.power_generation {
            return Err(invalid(
                "modern qualification crossed display power boundary",
            ));
        }

        if !Arc::ptr_eq(&proof.session, self.session.identity())
            || !same_transition_pin(proof.transition.as_ref(), transition)
            || proof.token != args.token
            || proof.scope != args.scope
            || proof.kind != args.kind
            || proof.out_fence != args.request_out_fence
        {
            return Err(invalid("modern color qualification identity mismatch"));
        }
        let mut request = self.build(args, transition.map(Arc::as_ref))?;
        if request != proof.request {
            return Err(invalid("modern color request changed after TEST_ONLY"));
        }
        if retry {
            self.test_request(&request, args.scope)?;
        }
        let mut out = -1i32;
        if args.request_out_fence {
            request.set_crtc(
                self.pipeline.crtc,
                self.pipeline.crtc_props.out_fence_ptr.unwrap(),
                std::ptr::addr_of_mut!(out) as u64,
            )?;
        }
        self.verify_revision(args.scope)?;
        let result = super::submit_atomic(
            self.session.fd(),
            &AtomicSubmission::page_flip(request, args.token),
            AtomicKmsErrorKind::FlipRejected,
            "modern primary atomic update",
        );
        proof.usage.complete(&result);
        let out_fence = super::submission::adopt_out_fence(out);
        match result {
            Ok(()) => {
                self.session
                    .record_accepted_batch(transition.map(Arc::as_ref));
                Ok(AtomicFlipSubmission {
                    out_fence,
                    omitted_properties: 0,
                })
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modern_color_executor_qualification_is_single_use_except_busy_retest() {
        let mut use_state = QualificationUse::default();
        assert!(!use_state.begin().unwrap());
        use_state.complete(&Err(AtomicKmsError::new(AtomicKmsErrorKind::Busy, "busy")));
        assert!(use_state.begin().unwrap());
        use_state.complete(&Ok(()));
        assert!(use_state.begin().is_err());
        let mut failed = QualificationUse::default();
        assert!(!failed.begin().unwrap());
        failed.complete(&Err(invalid("stale")));
        assert!(failed.begin().is_err());
        let mut mismatch = QualificationUse::default();
        assert!(!mismatch.begin().unwrap());
        // No actual ioctl after the first begin: mismatch consumes it too.
        assert!(mismatch.begin().is_err());
    }

    #[test]
    fn modern_color_executor_discovers_real_pipeline_without_submission() {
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
        let session = Arc::new(OwnedModernColorSession::discover(file.into()).unwrap());
        let executor = ModernPrimaryExecutor::discover(
            session,
            connector,
            crtc,
            u32::from_le_bytes(*b"XR24"),
            crate::core::OutputId::from_raw(1).unwrap(),
            1,
        )
        .unwrap();
        eprintln!(
            "modern executor primary plane {} CRTC {}: discovery only",
            executor.pipeline.plane.get(),
            executor.pipeline.crtc.get()
        );
        assert!(executor.pipeline.plane_props.color_pipeline.is_some());
        if let Some(cursor) = executor.pipeline.cursor_plane.as_ref() {
            let request = executor.cursor_request(None, None).unwrap();
            assert!(request.assignment_count() >= 2);
            assert!(
                request
                    .plane_writes()
                    .all(|(plane, role, _, _)| plane.get() == cursor.plane_id
                        && role == AtomicPlaneRole::Cursor)
            );
            assert!(!request.touches_object_kind(super::super::DrmObjectKind::ColorOp));
            eprintln!(
                "cursor plane {}: independent bypass request, no primary writes",
                cursor.plane_id
            );
        }
    }

    #[test]
    fn modern_color_executor_metadata_and_unique_getfb2_handles() {
        let scope = ColorProgramScope {
            output: crate::core::OutputId::from_raw(1).unwrap(),
            epoch: 1,
            crtc: 42,
            plane: super::super::PlaneId::new(65).unwrap(),
            role: AtomicPlaneRole::Primary,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 0,
        };
        let geometry = AtomicPlaneGeometry::fullscreen(1920, 1080).unwrap();
        let mut info = drm_sys::drm_mode_fb_cmd2 {
            width: 1920,
            height: 1080,
            pixel_format: scope.fourcc,
            flags: drm_sys::DRM_MODE_FB_MODIFIERS,
            pitches: [7680, 0, 0, 0],
            ..Default::default()
        };
        assert!(metadata_matches(&info, scope, geometry));
        info.flags = 0;
        assert!(!metadata_matches(&info, scope, geometry));
        info.flags = drm_sys::DRM_MODE_FB_MODIFIERS;
        assert!(!metadata_matches(
            &info,
            ColorProgramScope {
                modifier: 1,
                ..scope
            },
            geometry
        ));
        assert!(!metadata_matches(
            &info,
            ColorProgramScope { fourcc: 1, ..scope },
            geometry
        ));
        assert!(!metadata_matches(
            &info,
            scope,
            AtomicPlaneGeometry::fullscreen(1921, 1080).unwrap()
        ));
        assert_eq!(
            unique_handles([9, 9, 0, 10]).collect::<Vec<_>>(),
            vec![9, 10]
        );
    }
}
