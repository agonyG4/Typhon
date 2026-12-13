use std::os::fd::{AsRawFd, BorrowedFd, RawFd};

use super::{
    AtomicCursorVisualState, AtomicFlipSubmission, AtomicKmsError, AtomicKmsErrorKind,
    AtomicPipelineProperties, AtomicRequest, AtomicSubmission, FramebufferId, PageFlipToken,
    submit_atomic,
};
use crate::compositor::{DrmContentType, OutputPresentationMode};

/// Submit-only, cloneable metadata for the normal runtime Atomic path.
///
/// The DRM descriptor is borrowed by number. The runtime owns that descriptor
/// and joins the worker before the descriptor can be closed, revoked, restored,
/// or replaced. This type never performs DRM I/O in `Drop` and does not contain
/// restore or modeset state.
#[derive(Debug, Clone)]
pub struct AtomicCommitSubmitter {
    fd: RawFd,
    pipeline: AtomicPipelineProperties,
}

impl AtomicCommitSubmitter {
    pub(super) const fn new(fd: RawFd, pipeline: AtomicPipelineProperties) -> Self {
        Self { fd, pipeline }
    }

    pub const fn fd(&self) -> RawFd {
        self.fd
    }

    /// The current executor is a legacy-plane-color executor. Refuse to
    /// start it against modern plane properties instead of silently
    /// presenting buffers under untracked color state.
    pub fn requires_modern_color_contract(&self) -> bool {
        self.pipeline.plane_props.color_pipeline.is_some()
            || self.pipeline.cursor_plane.as_ref().is_some_and(|p| p.property_ids.color_pipeline.is_some())
            || self.pipeline.overlay_planes.iter().any(|p| p.property_ids.color_pipeline.is_some())
    }

    pub fn pipeline(&self) -> &AtomicPipelineProperties {
        &self.pipeline
    }

    pub fn submit_primary(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_with_presentation(
            framebuffer,
            token,
            cursor,
            in_fence,
            request_out_fence,
            test_only,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            cursor,
            true,
            in_fence,
            request_out_fence,
            test_only,
            presentation_mode,
            content_type,
            &[],
            None,
        )
    }

    /// Primary-plane update that also changes an overlay plane in the same
    /// atomic commit. `touch_cursor` selects whether the cursor plane state
    /// is written (as `cursor`) or left untouched.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_with_overlay_update(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlay: super::AtomicOverlayUpdate,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            cursor,
            touch_cursor,
            in_fence,
            request_out_fence,
            test_only,
            presentation_mode,
            content_type,
            std::slice::from_ref(&overlay),
            None,
        )
    }

    pub fn submit_primary_without_cursor(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            None,
            false,
            in_fence,
            request_out_fence,
            test_only,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
            &[],
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_without_cursor_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            None,
            false,
            in_fence,
            request_out_fence,
            test_only,
            presentation_mode,
            content_type,
            &[],
            None,
        )
    }

    pub fn test_primary(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        self.test_primary_with_presentation(
            framebuffer,
            token,
            cursor,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
        )
    }

    pub fn test_primary_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            cursor,
            true,
            None,
            false,
            true,
            presentation_mode,
            content_type,
            &[],
            None,
        )
        .map(|_| ())
    }

    pub fn test_primary_without_cursor(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
    ) -> Result<(), AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            None,
            false,
            None,
            false,
            true,
            OutputPresentationMode::Vsync,
            DrmContentType::Graphics,
            &[],
            None,
        )
        .map(|_| ())
    }

    /// Tests a primary framebuffer with full source-to-output geometry.
    ///
    /// The cursor plane is intentionally left untouched, matching the normal
    /// primary-only runtime update. This method can issue only TEST_ONLY.
    pub fn test_primary_with_geometry(
        &self,
        framebuffer: FramebufferId,
        geometry: super::AtomicPlaneGeometry,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        let mut request =
            AtomicRequest::primary_flip_with_geometry(&self.pipeline, framebuffer, geometry)?;
        request.set_presentation_state(
            &self.pipeline,
            OutputPresentationMode::Vsync,
            content_type,
        )?;
        request.set_test_input_fence_none(&self.pipeline)?;
        let submission = AtomicSubmission::test_only(request);
        self.submit_request(
            &submission,
            AtomicKmsErrorKind::TestOnlyRejected,
            "runtime atomic TEST_ONLY primary geometry probe",
        )
    }

    /// TEST_ONLY a primary-plane flip together with `overlay_framebuffer` on
    /// overlay plane `overlay_index`, leaving the cursor plane untouched. It
    /// answers whether the device accepts that client buffer (format,
    /// modifier, size, scaling) on the overlay next to the primary plane.
    /// This method can issue only TEST_ONLY.
    pub fn test_primary_with_overlay(
        &self,
        primary_framebuffer: FramebufferId,
        overlay_index: usize,
        overlay_framebuffer: FramebufferId,
        overlay_geometry: super::AtomicPlaneGeometry,
    ) -> Result<(), AtomicKmsError> {
        let overlay = self
            .pipeline
            .overlay_planes
            .get(overlay_index)
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingObject,
                    "pipeline has no such overlay plane",
                )
            })?;
        let mut request = AtomicRequest::primary_flip(
            self.pipeline.plane,
            self.pipeline.plane_props.fb_id,
            primary_framebuffer,
        )?;
        request.set_test_input_fence_none(&self.pipeline)?;
        request.append_overlay_plane(
            self.pipeline.crtc,
            overlay,
            overlay_framebuffer,
            overlay_geometry,
            None,
        )?;
        let submission = AtomicSubmission::test_only(request);
        self.submit_request(
            &submission,
            AtomicKmsErrorKind::TestOnlyRejected,
            "runtime atomic TEST_ONLY primary + overlay probe",
        )
    }

    /// Test exactly the same combined overlay writes as the real commit.
    #[allow(clippy::too_many_arguments)]
    pub fn test_primary_with_overlay_updates(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlays: &[super::AtomicOverlayUpdate],
    ) -> Result<(), AtomicKmsError> {
        self.submit_primary_inner(framebuffer, token, cursor, touch_cursor, None, false, true,
            presentation_mode, content_type, overlays, None).map(|_| ())
    }

    /// Test a direct client's actual acquire-fence contract together with
    /// the frozen primary/cursor/overlay assignment. TEST_ONLY does not
    /// present the buffer or consume userspace FD ownership.
    #[allow(clippy::too_many_arguments)]
    pub fn test_primary_with_acquire_fence(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        in_fence: BorrowedFd<'_>,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlays: &[super::AtomicOverlayUpdate],
    ) -> Result<(), AtomicKmsError> {
        if presentation_mode.is_async() {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "async direct presentation cannot carry an acquire fence",
            ));
        }
        self.submit_primary_inner(framebuffer, token, cursor, touch_cursor,
            Some(in_fence), false, true, presentation_mode, content_type,
            overlays, None).map(|_| ())
    }

    /// Worker-only real primary update; confirmed state must belong to the
    /// same output lifetime and follow a matching physical pageflip.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_with_confirmed_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlay: &[super::AtomicOverlayUpdate],
        confirmed: Option<(OutputPresentationMode, DrmContentType)>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            cursor,
            touch_cursor,
            in_fence,
            request_out_fence,
            false,
            presentation_mode,
            content_type,
            overlay,
            confirmed,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_primary_inner(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlay: &[super::AtomicOverlayUpdate],
        confirmed: Option<(OutputPresentationMode, DrmContentType)>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_geometry_bundle(framebuffer, token, cursor, touch_cursor,
            in_fence, request_out_fence, test_only, presentation_mode, content_type,
            overlay, confirmed, None, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_geometry_bundle(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>,
        touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>,
        request_out_fence: bool,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        overlay: &[super::AtomicOverlayUpdate],
        confirmed: Option<(OutputPresentationMode, DrmContentType)>,
        geometry: Option<super::AtomicPlaneGeometry>,
        expected_color_revision: Option<u64>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_geometry_bundle_with_cursor_fence(framebuffer, token, cursor, touch_cursor,
            in_fence, request_out_fence, test_only, presentation_mode, content_type, overlay,
            confirmed, geometry, expected_color_revision, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_geometry_bundle_with_cursor_fence(
        &self, framebuffer: FramebufferId, token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>, touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>, request_out_fence: bool, test_only: bool,
        presentation_mode: OutputPresentationMode, content_type: DrmContentType,
        overlay: &[super::AtomicOverlayUpdate], confirmed: Option<(OutputPresentationMode, DrmContentType)>,
        geometry: Option<super::AtomicPlaneGeometry>, expected_color_revision: Option<u64>,
        cursor_fence: Option<BorrowedFd<'_>>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_primary_geometry_bundle_with_cursor_delta(framebuffer, token, cursor, touch_cursor,
            in_fence, request_out_fence, test_only, presentation_mode, content_type, overlay,
            confirmed, geometry, expected_color_revision, cursor_fence, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_primary_geometry_bundle_with_cursor_delta(
        &self, framebuffer: FramebufferId, token: PageFlipToken,
        cursor: Option<&AtomicCursorVisualState>, touch_cursor: bool,
        in_fence: Option<BorrowedFd<'_>>, request_out_fence: bool, test_only: bool,
        presentation_mode: OutputPresentationMode, content_type: DrmContentType,
        overlay: &[super::AtomicOverlayUpdate], confirmed: Option<(OutputPresentationMode, DrmContentType)>,
        geometry: Option<super::AtomicPlaneGeometry>, expected_color_revision: Option<u64>,
        cursor_fence: Option<BorrowedFd<'_>>, confirmed_cursor: Option<&AtomicCursorVisualState>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        if cursor_fence.is_some() && (!touch_cursor || presentation_mode.is_async()) {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported, "cursor acquire requires synchronous cursor assignment"));
        }
        // This pointer is request-local and remains valid until the ioctl
        // returns. It never crosses the worker boundary in a payload.
        let mut out_fence_storage = -1i32;
        let out_fence_ptr = request_out_fence.then_some(std::ptr::addr_of_mut!(out_fence_storage));
        let mut request = AtomicRequest::primary_flip(
            self.pipeline.plane, self.pipeline.plane_props.fb_id, framebuffer)?;
        let cursor_omissions = if touch_cursor {
            let proof = confirmed_cursor.filter(|_| !test_only && cursor_fence.is_none()
                && !presentation_mode.is_async() && geometry.is_none() && overlay.is_empty());
            request.append_cursor_motion_delta(&self.pipeline, cursor, proof)?
        } else { 0 };
        if let (Some(property), Some(pointer)) = (self.pipeline.crtc_props.out_fence_ptr, out_fence_ptr) {
            request.set_crtc(self.pipeline.crtc, property, pointer as u64)?;
        }
        if let Some(geometry) = geometry {
            if presentation_mode.is_async() {
                return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                    "async primary update cannot change geometry"));
            }
            request.set_primary_geometry(&self.pipeline, geometry)?;
        }
        if let Some(fence) = cursor_fence {
            request.set_cursor_input_fence(&self.pipeline, cursor, fence.as_raw_fd())?;
        }
        let omitted_properties = cursor_omissions.saturating_add(request.set_presentation_state_delta(
            &self.pipeline, presentation_mode, content_type,
            if test_only { None } else { confirmed },
        )?);
        if presentation_mode.is_async() && touch_cursor {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "Async pageflip cannot mutate cursor-plane state",
            ));
        }
        if let Some(in_fence) = in_fence {
            let property = self.pipeline.plane_props.in_fence_fd.ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    "primary plane is missing required IN_FENCE_FD",
                )
            })?;
            request.set_plane(
                self.pipeline.plane,
                property,
                u64::try_from(in_fence.as_raw_fd()).map_err(|_| {
                    AtomicKmsError::new(
                        AtomicKmsErrorKind::MissingProperty,
                        "Atomic input fence FD is negative",
                    )
                })?,
            )?;
        } else if test_only && !presentation_mode.is_async() {
            request.set_test_input_fence_none(&self.pipeline)?;
        }
        if !overlay.is_empty() {
            if presentation_mode.is_async() {
                return Err(AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "Async pageflip cannot mutate overlay-plane state",
                ));
            }
            request.append_overlay_updates(&self.pipeline, overlay)?;
        }
        // The request has already sampled the managed CTM. Reject a stale
        // direct contract before the ioctl, rather than qualifying or
        // submitting a different color state under the same evidence key.
        if expected_color_revision.is_some() {
            validate_primary_color_revision(expected_color_revision, super::color::managed_crtc_ctm_revision())?;
        }
        let submission =
            AtomicSubmission::for_presentation(request, token, presentation_mode, test_only);
        let result = self.submit_request(
            &submission,
            if test_only {
                AtomicKmsErrorKind::TestOnlyRejected
            } else {
                AtomicKmsErrorKind::FlipRejected
            },
            if test_only {
                "runtime atomic TEST_ONLY primary update"
            } else {
                "runtime atomic primary update"
            },
        );
        match result {
            Ok(()) if !test_only => Ok(AtomicFlipSubmission {
                out_fence: super::submission::adopt_out_fence(out_fence_storage),
                omitted_properties,
            }),
            Ok(()) => Ok(AtomicFlipSubmission {
                out_fence: None,
                omitted_properties: 0,
            }),
            Err(error) => {
                drop(super::submission::adopt_out_fence(out_fence_storage));
                Err(error)
            }
        }
    }

    /// Submit an overlay-only atomic update. The worker is responsible for
    /// qualifying the immutable plane set and the exact presented primary.
    pub fn submit_overlay_only(
        &self,
        updates: &[super::AtomicOverlayUpdate],
        token: PageFlipToken,
        test_only: bool,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        let request = AtomicRequest::overlay_only(&self.pipeline, updates)?;
        let submission = if test_only {
            AtomicSubmission::test_only(request)
        } else {
            AtomicSubmission::page_flip(request, token)
        };
        self.submit_request(
            &submission,
            if test_only { AtomicKmsErrorKind::TestOnlyRejected } else { AtomicKmsErrorKind::FlipRejected },
            "runtime atomic overlay-only update",
        )?;
        Ok(AtomicFlipSubmission { out_fence: None, omitted_properties: 0 })
    }

    /// One synchronous plane-only atomic request, preserving primary and
    /// presentation state. A combined TEST_ONLY must precede submission.
    pub fn submit_overlay_cursor(
        &self, updates: &[super::AtomicOverlayUpdate], cursor: Option<&AtomicCursorVisualState>,
        cursor_fence: Option<BorrowedFd<'_>>, token: PageFlipToken, test_only: bool,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        let mut request = AtomicRequest::overlay_cursor(&self.pipeline, updates, cursor)?;
        if let Some(fence) = cursor_fence {
            request.set_cursor_input_fence(&self.pipeline, cursor, fence.as_raw_fd())?;
        }
        let submission = if test_only { AtomicSubmission::test_only(request) }
            else { AtomicSubmission::page_flip(request, token) };
        self.submit_request(&submission,
            if test_only { AtomicKmsErrorKind::TestOnlyRejected } else { AtomicKmsErrorKind::FlipRejected },
            "runtime atomic overlay and cursor update")?;
        Ok(AtomicFlipSubmission { out_fence: None, omitted_properties: 0 })
    }

    pub fn submit_cursor(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        token: PageFlipToken,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_cursor_delta(cursor, token, test_only, presentation_mode, content_type, None, None)
    }

    /// The worker provides confirmed values only after an exact flip ACK.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_cursor_delta(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        token: PageFlipToken,
        test_only: bool,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
        confirmed_cursor: Option<&AtomicCursorVisualState>,
        confirmed_presentation: Option<(OutputPresentationMode, DrmContentType)>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        self.submit_cursor_delta_with_fence(cursor, token, test_only, presentation_mode, content_type,
            confirmed_cursor, confirmed_presentation, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit_cursor_delta_with_fence(
        &self, cursor: Option<&AtomicCursorVisualState>, token: PageFlipToken, test_only: bool,
        presentation_mode: OutputPresentationMode, content_type: DrmContentType,
        confirmed_cursor: Option<&AtomicCursorVisualState>,
        confirmed_presentation: Option<(OutputPresentationMode, DrmContentType)>,
        cursor_fence: Option<BorrowedFd<'_>>,
    ) -> Result<AtomicFlipSubmission, AtomicKmsError> {
        if presentation_mode.is_async() {
            return Err(AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                "Async pageflip cannot mutate cursor-plane state"));
        }
        let (mut request, cursor_omissions) = AtomicRequest::cursor_motion_delta(
            &self.pipeline, cursor, if test_only || cursor_fence.is_some() { None } else { confirmed_cursor },
        )?;
        if let Some(fence) = cursor_fence {
            request.set_cursor_input_fence(&self.pipeline, cursor, fence.as_raw_fd())?;
        }
        let omitted_properties = cursor_omissions + request.set_presentation_state_delta(
            &self.pipeline, presentation_mode, content_type,
            if test_only { None } else { confirmed_presentation },
        )?;
        let submission = if test_only {
            AtomicSubmission::test_only(request)
        } else {
            AtomicSubmission::page_flip(request, token)
        };
        // SAFETY: the runtime owns the DRM fd and joins the worker before the
        // fd can be closed, revoked, restored, or replaced.
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &submission,
            if test_only {
                AtomicKmsErrorKind::TestOnlyRejected
            } else {
                AtomicKmsErrorKind::FlipRejected
            },
            if test_only {
                "runtime atomic TEST_ONLY cursor update"
            } else {
                "runtime atomic cursor update"
            },
        )?;
        Ok(AtomicFlipSubmission {
            out_fence: None,
            omitted_properties,
        })
    }

    pub fn test_cursor(
        &self,
        cursor: Option<&AtomicCursorVisualState>,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        if presentation_mode.is_async() {
            return Err(AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "Async TEST_ONLY cannot mutate cursor-plane state",
            ));
        }
        let mut request = AtomicRequest::cursor_only(&self.pipeline, cursor)?;
        request.set_presentation_state(&self.pipeline, presentation_mode, content_type)?;
        let submission = AtomicSubmission::test_only(request);
        // SAFETY: the runtime owns the DRM fd and joins the worker before the
        // fd can be closed, revoked, restored, or replaced.
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(
            fd,
            &submission,
            AtomicKmsErrorKind::TestOnlyRejected,
            "runtime atomic TEST_ONLY cursor update",
        )
    }

    pub fn test_primary_without_cursor_with_presentation(
        &self,
        framebuffer: FramebufferId,
        token: PageFlipToken,
        presentation_mode: OutputPresentationMode,
        content_type: DrmContentType,
    ) -> Result<(), AtomicKmsError> {
        self.submit_primary_inner(
            framebuffer,
            token,
            None,
            false,
            None,
            false,
            true,
            presentation_mode,
            content_type,
            &[],
            None,
        )
        .map(|_| ())
    }

    fn submit_request(
        &self,
        submission: &AtomicSubmission,
        error_kind: AtomicKmsErrorKind,
        operation: &'static str,
    ) -> Result<(), AtomicKmsError> {
        // SAFETY: the runtime owns the DRM fd and joins the worker before the
        // fd can be closed, revoked, restored, or replaced.
        let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
        submit_atomic(fd, submission, error_kind, operation)
    }
}

#[cfg(test)]
mod tests {
    use super::AtomicCommitSubmitter;

    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    #[test]
    fn submitter_is_send_sync_without_an_unsafe_impl() {
        assert_send::<AtomicCommitSubmitter>();
        assert_sync::<AtomicCommitSubmitter>();
    }
}

fn validate_primary_color_revision(expected: Option<u64>, observed: Option<u64>) -> Result<(), AtomicKmsError> {
    if expected.is_some() && expected != observed {
        return Err(AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy,
            "direct primary color revision changed before atomic submission"));
    }
    Ok(())
}

#[cfg(test)]
mod color_revision_tests {
    use super::*;
    #[test]
    fn direct_revision_rejects_changed_or_unstable_color_state() {
        assert!(validate_primary_color_revision(Some(2),Some(2)).is_ok());
        assert!(validate_primary_color_revision(Some(2),Some(4)).is_err());
        assert!(validate_primary_color_revision(Some(2),None).is_err());
        assert!(validate_primary_color_revision(None,None).is_ok());
    }
}
