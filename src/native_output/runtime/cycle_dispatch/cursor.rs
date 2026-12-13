use super::*;

impl NativeRuntime {
    pub(super) fn queue_cursor_operation(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        operation: CursorIoOperation,
    ) -> Option<ControlResponse> {
        if self.pending_cursor_job.is_some() {
            self.cursor_manager.note_cursor_job_busy();
            return Some(cursor_failure(
                request_id,
                oblivion_one::cursor_manager::CursorManagerError::ResourceBusy,
            ));
        }
        if let CursorIoOperation::Apply { configuration, .. } = &operation
            && self.cursor_manager.is_no_op(configuration)
        {
            self.cursor_manager.note_no_op();
            return Some(cursor_snapshot_response(self, request_id));
        }
        if let Err(error) = self.cursor_manager.ensure_mutation_capacity() {
            self.cursor_manager.note_cursor_job_busy();
            return Some(cursor_failure(request_id, error));
        }
        let Some(worker) = self.cursor_io_worker.as_ref() else {
            self.cursor_manager.note_worker_unavailable();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            ));
        };
        if !worker.is_available() {
            self.cursor_manager.note_worker_unavailable();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            ));
        }
        let job_id = CursorJobId(self.next_cursor_job_id.max(1));
        self.next_cursor_job_id = self.next_cursor_job_id.saturating_add(1).max(1);
        let operation = match operation {
            CursorIoOperation::Apply {
                configuration,
                persist,
                kind,
                ..
            } => CursorIoOperation::Apply {
                job_id,
                configuration,
                persist,
                kind,
            },
            CursorIoOperation::Reload { .. } => CursorIoOperation::Reload { job_id },
        };
        self.pending_cursor_job = Some(PendingCursorJob {
            token,
            request_id,
            job_id,
        });
        match worker.submit(operation) {
            Ok(()) => {
                self.cursor_manager.note_cursor_job_submitted();
                None
            }
            Err(CursorIoSubmitError::Busy) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_cursor_job_busy();
                Some(cursor_failure(
                    request_id,
                    oblivion_one::cursor_manager::CursorManagerError::ResourceBusy,
                ))
            }
            Err(CursorIoSubmitError::Closed) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_worker_unavailable();
                Some(ControlResponse::failure(
                    request_id,
                    ControlError::new(ControlErrorCode::Internal, "cursor I/O worker closed")
                        .with_detail("cursor_io_unavailable"),
                ))
            }
            Err(CursorIoSubmitError::Unavailable) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_worker_unavailable();
                Some(ControlResponse::failure(
                    request_id,
                    ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                        .with_detail("cursor_io_unavailable"),
                ))
            }
        }
    }

    pub(super) fn cursor_snapshot(&self) -> oblivion_one::control_snapshots::CursorSnapshot {
        self.cursor_manager.snapshot(self.cursor_backend_snapshot())
    }

    fn cursor_backend_snapshot(&self) -> oblivion_one::control_snapshots::CursorBackendSnapshot {
        if self.head.scanout_destroyed {
            oblivion_one::control_snapshots::CursorBackendSnapshot::Unavailable
        } else if !resolve_native_cursor_for_server(&self.server, &self.input_state).visible {
            oblivion_one::control_snapshots::CursorBackendSnapshot::Hidden
        } else {
            match self.head.cursor_render_mode {
                NativeCursorRenderMode::Hardware => {
                    oblivion_one::control_snapshots::CursorBackendSnapshot::Hardware
                }
                NativeCursorRenderMode::Software | NativeCursorRenderMode::SoftwareClient => {
                    oblivion_one::control_snapshots::CursorBackendSnapshot::Software
                }
            }
        }
    }

    /// The requested source and the last physically presented cursor can
    /// differ while a KMS transaction is in flight. Expose both in doctor.
    pub(super) fn cursor_presentation_diagnostic(&self) -> String {
        let resolved = resolve_native_cursor_for_server(&self.server, &self.input_state);
        let presented = self.head.presented_planes.cursor;
        let client = self.server.client_cursor_render_state().map(|cursor| {
            (cursor.surface.surface_id, cursor.surface.width, cursor.surface.height,
                cursor.hotspot_x, cursor.hotspot_y, cursor.surface.buffer_source())
        });
        format!(
            "resolved={:?} visible={} client_hidden={} client_surface={:?} magnifier={} presented_delivery={:?} presented_visible={} presented_source={:?} presented_fb={:?} kms_current={:?}",
            resolved.source, resolved.visible, self.server.client_cursor_explicitly_hidden(),
            client, self.server.cursor_magnifier_active(), presented.delivery,
            presented.visible, presented.source, presented.framebuffer_id,
            self.head.atomic_cursor.as_ref().map(|cursor| (cursor.current().visible, cursor.current().framebuffer_id)),
        )
    }

    pub(super) fn cursor_configuration_doctor_severity(&self) -> DoctorSeverity {
        cursor_configuration_doctor_severity(
            !self.head.scanout_destroyed,
            true,
            true,
            self.cursor_manager.active_configuration()
                == self.cursor_manager.desired_configuration(),
            self.cursor_manager.persistence(),
            self.cursor_manager.asset_source(),
        )
    }

    pub(super) fn publish_cursor_change(
        &mut self,
        change: oblivion_one::cursor_manager::CursorChange,
    ) {
        if !change.published {
            return;
        }
        self.xwayland.set_cursor_configuration(self.cursor_manager.desired_configuration().clone());
        let base = super::super::presentation_cursor::active_cursor_image(
            &self.server,
            &mut self.cursor_manager,
        );
        self.cursor_image = self
            .cursor_manager
            .animated_frame(base, std::time::Instant::now());
        self.frame_renderer
            .set_cursor_image(self.cursor_image.clone());
        self.head
            .scanout
            .set_cursor_image(self.cursor_image.clone());
        oblivion_one::cursor_theme::install_shared_compositor_cursor(self.cursor_image.clone());
        self.queued_redraw_requested = true;
    }
}
