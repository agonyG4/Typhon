use super::super::payload::{KmsCursorUpdate, KmsPrimaryUpdate};
use super::{
    AtomicKmsWorkerExecutor, KmsCommitExecutor, KmsWorkerSubmission, KmsWorkerSubmitFailure,
};
use crate::native_output::kms_worker::{KmsCommitJob, KmsTestOnlyPolicy};
use crate::native_output::presentation::cursor_trace::{
    CursorKmsAssignment, CursorKmsSubmitContext, trace_cursor_kms_submit,
};
use oblivion_one::native::kms::{AtomicKmsError, AtomicKmsErrorKind, AtomicOverlayUpdate};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};

impl KmsCommitExecutor for AtomicKmsWorkerExecutor {
    fn property_deltas_enabled(&self) -> bool {
        self.property_deltas
    }

    fn overlay_test_color_revision(&self) -> Option<u64> {
        oblivion_one::native::kms::color::managed_crtc_ctm_revision()
    }
    fn test_primary_geometry(
        &self,
        framebuffer: oblivion_one::native::kms::FramebufferId,
        geometry: oblivion_one::native::kms::AtomicPlaneGeometry,
        content_type: oblivion_one::compositor::DrmContentType,
    ) -> Result<(), KmsWorkerSubmitFailure> {
        self.submitter
            .test_primary_with_geometry(framebuffer, geometry, content_type)
            .map_err(|error| KmsWorkerSubmitFailure { error })
    }

    fn test_only(&self, job: &KmsCommitJob) -> Result<(), KmsWorkerSubmitFailure> {
        let overlay = job.overlay.kms_updates().map_err(|error| KmsWorkerSubmitFailure { error })?;
        self.test_with_prepared_overlays(job, &overlay)
    }

    fn test_with_prepared_overlays(
        &self, job: &KmsCommitJob, overlay: &[AtomicOverlayUpdate],
    ) -> Result<(), KmsWorkerSubmitFailure> {
        if job.owners.color().is_some() {
            return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported,
                "modern color job requires a modern executor"));
        }
        let presentation_mode = job.presentation_mode();
        let content_type = job.content_type();
        if presentation_mode.is_async() && matches!(&job.primary, KmsPrimaryUpdate::Unchanged) {
            return Err(KmsWorkerSubmitFailure {
                error: AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "Async TEST_ONLY cannot be a cursor-only update",
                ),
            });
        }
        let touch_cursor = !matches!(&job.cursor, KmsCursorUpdate::Unchanged);
        let cursor = match &job.cursor {
            KmsCursorUpdate::Set(state) => Some(state),
            KmsCursorUpdate::Disable | KmsCursorUpdate::Unchanged => None,
        };
        let cursor_fence = job.cursor_pin.as_ref().and_then(|pin| pin.acquire_fence());
        if matches!(job.primary, KmsPrimaryUpdate::Unchanged) && !overlay.is_empty() && touch_cursor {
            if presentation_mode != oblivion_one::compositor::OutputPresentationMode::Vsync {
                return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, "overlay cursor fusion requires fixed VSync"));
            }
            return self.submitter.submit_overlay_cursor(overlay, cursor, cursor_fence, job.token, true)
                .map(|_| ()).map_err(|error| KmsWorkerSubmitFailure { error });
        }
        if cursor_fence.is_some() {
            if presentation_mode.is_async() || !touch_cursor {
                return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, "invalid cursor acquire assignment"));
            }
            let result = match &job.primary {
                KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence, .. } =>
                    self.submitter.submit_primary_geometry_bundle_with_cursor_fence(
                        *framebuffer, job.token, cursor, touch_cursor, in_fence.as_ref().map(|fence| fence.as_fd()),
                        false, true, presentation_mode, content_type, overlay, None, job.primary_geometry,
                        job.direct_primary_lease.as_ref().map(|lease| lease.validation_key().color_revision), cursor_fence),
                KmsPrimaryUpdate::Unchanged if overlay.is_empty() =>
                    self.submitter.submit_cursor_delta_with_fence(cursor, job.token, true, presentation_mode, content_type, None, None, cursor_fence),
                _ => return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, "cursor acquire with independent overlays unsupported")),
            };
            return result.map(|_| ()).map_err(|error| KmsWorkerSubmitFailure { error });
        }
        let color_revision = job.direct_primary_lease.as_ref().map(|lease| lease.validation_key().color_revision);
        if color_revision.is_some() && presentation_mode.is_async()
            && matches!(&job.primary, KmsPrimaryUpdate::Framebuffer { in_fence: Some(_), .. })
        {
            return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported,
                "async direct TEST_ONLY cannot carry an acquire fence"));
        }
        if (job.primary_geometry.is_some() || color_revision.is_some())
            && let KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence, .. } = &job.primary
        {
            return self.submitter.submit_primary_geometry_bundle(
                *framebuffer, job.token, cursor, touch_cursor,
                in_fence.as_ref().map(|fence| fence.as_fd()), false, true,
                presentation_mode, content_type, overlay, None, job.primary_geometry, color_revision,
            ).map(|_| ()).map_err(|error| KmsWorkerSubmitFailure { error });
        }
        let test = match &job.primary {
            KmsPrimaryUpdate::Framebuffer { framebuffer, in_fence: Some(fence), .. }
                if matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::DirectPrimary { .. }) =>
            {
                self.submitter.test_primary_with_acquire_fence(
                    *framebuffer, job.token, cursor, touch_cursor, fence.as_fd(),
                    presentation_mode, content_type, overlay,
                )
            }
            KmsPrimaryUpdate::Framebuffer { framebuffer, .. } if !overlay.is_empty() => self
                .submitter
                .test_primary_with_overlay_updates(
                    *framebuffer,
                    job.token,
                    cursor,
                    touch_cursor,
                    presentation_mode,
                    content_type,
                    overlay,
                )
                .map(|_| ()),
            KmsPrimaryUpdate::Unchanged if !overlay.is_empty() => {
                self.submitter.submit_overlay_only(overlay, job.token, true).map(|_| ())
            },
            KmsPrimaryUpdate::Framebuffer { framebuffer, .. } if touch_cursor => {
                self.submitter.test_primary_with_presentation(
                    *framebuffer,
                    job.token,
                    cursor,
                    presentation_mode,
                    content_type,
                )
            }
            KmsPrimaryUpdate::Framebuffer { framebuffer, .. } => self
                .submitter
                .test_primary_without_cursor_with_presentation(
                    *framebuffer,
                    job.token,
                    presentation_mode,
                    content_type,
                ),
            KmsPrimaryUpdate::Unchanged => {
                self.submitter
                    .test_cursor(cursor, presentation_mode, content_type)
            }
        };
        test.map(|_| ())
            .map_err(|error| KmsWorkerSubmitFailure { error })
    }

    fn submit(&self, job: &KmsCommitJob) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.submit_with_confirmed_presentation(job, None)
    }
    fn submit_with_confirmed_presentation(
        &self,
        job: &KmsCommitJob,
        confirmed: Option<(
            oblivion_one::compositor::OutputPresentationMode,
            oblivion_one::compositor::DrmContentType,
        )>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        self.submit_with_confirmed_planes(job, confirmed, &[])
    }

    fn submit_with_confirmed_planes(
        &self,
        job: &KmsCommitJob,
        confirmed: Option<(
            oblivion_one::compositor::OutputPresentationMode,
            oblivion_one::compositor::DrmContentType,
        )>,
        confirmed_overlays: &[oblivion_one::native::kms::AtomicOverlayUpdate],
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        let overlay = job.overlay.kms_updates().map_err(|error| KmsWorkerSubmitFailure { error })?;
        self.submit_with_prepared_overlays(job, &overlay, self.property_deltas, confirmed, confirmed_overlays, None, None)
    }

    fn submit_with_prepared_overlays(
        &self, job: &KmsCommitJob, overlays: &[AtomicOverlayUpdate],
        deltas_enabled: bool,
        confirmed: Option<(oblivion_one::compositor::OutputPresentationMode, oblivion_one::compositor::DrmContentType)>,
        confirmed_overlays: &[AtomicOverlayUpdate],
        confirmed_geometry: Option<oblivion_one::native::kms::AtomicPlaneGeometry>,
        confirmed_cursor: Option<oblivion_one::native::kms::AtomicCursorVisualState>,
    ) -> Result<KmsWorkerSubmission, KmsWorkerSubmitFailure> {
        let deltas_enabled = self.property_deltas && deltas_enabled;
        let confirmed = if deltas_enabled { confirmed } else { None };
        if job.owners.color().is_some() {
            return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported,
                "modern color job requires a modern executor"));
        }
        let presentation_mode = job.presentation_mode();
        let content_type = job.content_type();
        if presentation_mode.is_async() && matches!(&job.primary, KmsPrimaryUpdate::Unchanged) {
            return Err(KmsWorkerSubmitFailure {
                error: AtomicKmsError::new(
                    AtomicKmsErrorKind::Unsupported,
                    "Async pageflip cannot be a cursor-only update",
                ),
            });
        }
        let touch_cursor = !matches!(&job.cursor, KmsCursorUpdate::Unchanged);
        let cursor = match &job.cursor {
            KmsCursorUpdate::Set(state) => Some(state),
            KmsCursorUpdate::Disable | KmsCursorUpdate::Unchanged => None,
        };
        if touch_cursor {
            let cursor_epoch = match job.kind {
                crate::native_output::runtime::AtomicCommitKind::PlaneDelta {
                    cursor_epoch,
                    ..
                } => Some(cursor_epoch),
                crate::native_output::runtime::AtomicCommitKind::OverlayDelta { .. } => None,
                crate::native_output::runtime::AtomicCommitKind::CompositedPrimary { .. }
                | crate::native_output::runtime::AtomicCommitKind::DirectPrimary { .. } => job
                    .owners
                    .trace_reveal()
                    .and_then(|snapshot| snapshot.expected_epoch),
            };
            trace_cursor_kms_submit(
                self.submitter.pipeline(),
                match &job.cursor {
                    KmsCursorUpdate::Set(state) => CursorKmsAssignment::Set(state),
                    KmsCursorUpdate::Disable => CursorKmsAssignment::Disable,
                    KmsCursorUpdate::Unchanged => CursorKmsAssignment::Unchanged,
                },
                CursorKmsSubmitContext {
                    output_id: job.output_id,
                    output_generation: job.output_epoch.get(),
                    transaction_id: Some(job.transaction_id),
                    token: job.token,
                    crtc_id: job.crtc_id,
                    cursor_epoch,
                    cursor_revision: job
                        .owners
                        .trace_reveal()
                        .and_then(|snapshot| snapshot.expected_revision)
                        .or_else(|| job.owners.cursor().map(|owner| owner.revision)),
                    submission_kind: if matches!(&job.primary, KmsPrimaryUpdate::Unchanged) {
                        "cursor_only"
                    } else {
                        "primary_plus_cursor"
                    },
                    transport: "worker",
                    delivery: job.cursor_delivery,
                },
            );
        }
        if matches!(job.kind, crate::native_output::runtime::AtomicCommitKind::DirectPrimary { .. })
            && presentation_mode.is_async()
            && matches!(&job.primary, KmsPrimaryUpdate::Framebuffer { in_fence: Some(_), .. })
        {
            return Err(KmsWorkerSubmitFailure {
                error: AtomicKmsError::new(AtomicKmsErrorKind::Unsupported,
                    "async direct submission would discard its acquire fence"),
            });
        }
        let input_fence = match &job.primary {
            KmsPrimaryUpdate::Framebuffer { in_fence, .. } if !presentation_mode.is_async() => {
                in_fence.as_ref().map(|fence| {
                    // SAFETY: the job-owned fence remains alive through the ioctl.
                    unsafe { BorrowedFd::borrow_raw(fence.as_raw_fd()) }
                })
            }
            _ => None,
        };
        // Borrow the immutable writes in the ordinary case. Only construct
        // a filtered view if at least one exact confirmed attachment can be
        // omitted. Logical ownership always retains the original list.
        let mut overlay_omissions = 0u8;
        let filtered;
        let overlay = if deltas_enabled && matches!(job.primary, KmsPrimaryUpdate::Framebuffer { .. })
            && overlays.iter().any(|update| can_omit_overlay_write(update, confirmed_overlays))
        {
            filtered = overlays.iter().copied().filter(|update| {
                if !can_omit_overlay_write(update, confirmed_overlays) { return true; }
                // Count the actual property writes avoided, not the number
                // of logical owners. The full payload survives for ACK.
                let Some(plane) = self.submitter.pipeline().overlay_planes.iter()
                    .find(|plane| plane.plane_id == update.plane_id()) else { return true; };
                let count = match update {
                    AtomicOverlayUpdate::Detach { .. } => 2,
                    AtomicOverlayUpdate::Attach { .. } => 10
                        + u8::from(plane.property_ids.rotation.is_some())
                        + u8::from(plane.property_ids.damage_clips.is_some()),
                };
                overlay_omissions = overlay_omissions.saturating_add(count);
                false
            }).collect::<smallvec::SmallVec<[AtomicOverlayUpdate; 4]>>();
            filtered.as_slice()
        } else { overlays };
        job.validate_direct_fence_before_submit()
            .map_err(|error| KmsWorkerSubmitFailure { error })?;
        let omit_geometry = deltas_enabled && confirmed_geometry.is_some()
            && confirmed_geometry == job.primary_geometry
            && job.test_policy.effective() == KmsTestOnlyPolicy::Skip;
        let geometry = if omit_geometry { None } else { job.primary_geometry };
        let geometry_omissions = if omit_geometry {
            let props = &self.submitter.pipeline().plane_props;
            9 + u8::from(props.rotation.is_some()) + u8::from(props.damage_clips.is_some())
        } else { 0 };
        let original_cursor_fence = job.cursor_pin.as_ref().and_then(|pin| pin.acquire_fence());
        // Only an exact, physically confirmed image generation proves the
        // acquire dependency was consumed. The job keeps its lifetime pin.
        let cursor_fence = original_cursor_fence.filter(|_| {
            !(deltas_enabled && confirmed.is_some()
                && confirmed_cursor_acquire_consumed(cursor, confirmed_cursor.as_ref()))
        });
        if original_cursor_fence.is_some() && (presentation_mode.is_async() || !touch_cursor
            || (matches!(job.primary, KmsPrimaryUpdate::Unchanged) && !overlay.is_empty()
                && presentation_mode != oblivion_one::compositor::OutputPresentationMode::Vsync)) {
            return Err(KmsWorkerSubmitFailure::new(AtomicKmsErrorKind::Unsupported, "unsupported cursor acquire submission"));
        }
        let submission = match &job.primary {
            KmsPrimaryUpdate::Framebuffer {
                framebuffer,
                request_out_fence,
                ..
            } => {
                use std::sync::atomic::Ordering;
                let proof = confirmed_cursor.as_ref().filter(|_| {
                    deltas_enabled && confirmed.is_some() && job.owners.late_motion().is_some()
                        && job.primary_geometry.is_none() && overlays.is_empty()
                        && cursor_fence.is_none() && !self.cursor_deltas_rejected.load(Ordering::Relaxed)
                });
                let submit = |proof: Option<&oblivion_one::native::kms::AtomicCursorVisualState>| {
                    self.submitter.submit_primary_geometry_bundle_with_cursor_delta(
                        *framebuffer, job.token, cursor, touch_cursor, input_fence, *request_out_fence,
                        false, presentation_mode, content_type, overlay, confirmed, geometry,
                        job.direct_primary_lease.as_ref().map(|lease| lease.validation_key().color_revision),
                        cursor_fence, proof)
                };
                let result = submit(proof);
                if proof.is_some() && result.as_ref().err().is_some_and(|error|
                    matches!(error.raw_os_error(), Some(libc::EINVAL) | Some(libc::EOPNOTSUPP)))
                {
                    self.cursor_deltas_rejected.store(true, Ordering::Relaxed);
                    // The worker owns the frozen fallback for late motion.
                    // Return the error so it can restore that state and retry
                    // once, rather than retrying this optional override first.
                    result
                } else { result }
            },
            KmsPrimaryUpdate::Unchanged if !overlay.is_empty() => {
                if touch_cursor {
                    self.submitter.submit_overlay_cursor(overlay, cursor, cursor_fence, job.token, false)
                } else {
                    self.submitter.submit_overlay_only(overlay, job.token, false)
                }
            },
            KmsPrimaryUpdate::Unchanged => {
                use std::sync::atomic::Ordering;
                let proof = confirmed_cursor.as_ref().filter(|_| {
                    deltas_enabled && confirmed.is_some() && cursor_fence.is_none()
                        && !self.cursor_deltas_rejected.load(Ordering::Relaxed)
                });
                // Only an actual confirmed cursor commit proves that the
                // persistent presentation properties were written as well.
                let result = self.submitter.submit_cursor_delta_with_fence(
                    cursor, job.token, false, presentation_mode, content_type,
                    proof, confirmed.filter(|_| proof.is_some()), cursor_fence,
                );
                // A rejected atomic ioctl has not changed hardware state.
                // Retry the full request once on capability errors only;
                // EBUSY and other transient failures retain existing recovery.
                if proof.is_some() && result.as_ref().err().is_some_and(|error| {
                    matches!(error.raw_os_error(), Some(libc::EINVAL) | Some(libc::EOPNOTSUPP))
                }) {
                    self.cursor_deltas_rejected.store(true, Ordering::Relaxed);
                    self.submitter.submit_cursor(cursor, job.token, false, presentation_mode, content_type)
                } else {
                    result
                }
            },
        };
        submission
            .map(|submission| KmsWorkerSubmission {
                out_fence: submission.out_fence,
                omitted_properties: submission.omitted_properties.saturating_add(geometry_omissions)
                    .saturating_add(overlay_omissions),
            })
            .map_err(|error| KmsWorkerSubmitFailure { error })
    }
}

/// The worker only passes confirmed_cursor after exact output/CRTC pageflip
/// acknowledgement. Matching FB alone is insufficient: a new surface commit
/// can reuse the same imported FB with a different producer fence.
fn confirmed_cursor_acquire_consumed(
    next: Option<&oblivion_one::native::kms::AtomicCursorVisualState>,
    confirmed: Option<&oblivion_one::native::kms::AtomicCursorVisualState>,
) -> bool {
    match (next, confirmed) {
        (Some(next), Some(old)) if next.visible && old.visible && next.framebuffer_id.is_some() => {
            let mut previous = *old;
            previous.x = next.x;
            previous.y = next.y;
            previous == *next
        }
        _ => false,
    }
}

fn can_omit_overlay_write(update: &AtomicOverlayUpdate, confirmed: &[AtomicOverlayUpdate]) -> bool {
    // Detach only with explicit positive proof; an absent plane is unknown.
    confirmed.contains(update)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId, PlaneId};

    #[test]
    fn cursor_acquire_omission_requires_exact_confirmed_image() {
        use oblivion_one::native::kms::AtomicCursorVisualState;
        let old = AtomicCursorVisualState {
            visible: true, framebuffer_id: Some(42), image_generation: 8,
            ..AtomicCursorVisualState::hidden(32, 32)
        };
        let next = AtomicCursorVisualState { x: 10, y: -2, ..old };
        assert!(confirmed_cursor_acquire_consumed(Some(&next), Some(&old)));
        assert!(!confirmed_cursor_acquire_consumed(Some(&next), None));
        assert!(!confirmed_cursor_acquire_consumed(None, Some(&old)));
        for changed in [
            AtomicCursorVisualState { image_generation: 9, ..next },
            AtomicCursorVisualState { framebuffer_id: Some(43), ..next },
            AtomicCursorVisualState { hotspot_x: 1, ..next },
            AtomicCursorVisualState { width: 64, ..next },
            AtomicCursorVisualState { visible: false, ..next },
        ] {
            assert!(!confirmed_cursor_acquire_consumed(Some(&changed), Some(&old)));
        }
    }

    #[test]
    fn only_exact_confirmed_overlay_writes_are_omitted() {
        let attach = AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(8).unwrap(),
            framebuffer: FramebufferId::new(70).unwrap(),
            geometry: AtomicPlaneGeometry::fullscreen(320, 240).unwrap(),
        };
        let different = AtomicOverlayUpdate::Attach {
            plane_id: PlaneId::new(9).unwrap(),
            framebuffer: FramebufferId::new(70).unwrap(),
            geometry: AtomicPlaneGeometry::fullscreen(320, 240).unwrap(),
        };
        let detach = AtomicOverlayUpdate::Detach { plane_id: PlaneId::new(10).unwrap() };
        let mut updates: smallvec::SmallVec<[AtomicOverlayUpdate; 4]> = smallvec::smallvec![attach, different, detach];
        updates.retain(|update| !can_omit_overlay_write(update, &[attach, detach]));
        assert_eq!(updates.as_slice(), &[different]);
        assert!(!can_omit_overlay_write(&detach, &[attach]));
        assert!(!can_omit_overlay_write(&attach, &[detach]));
    }
}
