use super::*;

impl NativeRuntime {
    pub(in crate::native_output::runtime) fn service_control_events(
        &mut self,
        wakeup: &NativeWakeup,
    ) -> NativeResult<()> {
        if !wakeup.reasons.control() {
            return Ok(());
        }
        let pending = self.control_server.service_events(
            &mut self.event_loop,
            &wakeup.control_events,
            oblivion_one::native::control::MAX_CONTROL_OPERATIONS_PER_CYCLE,
        )?;
        for (token, request) in pending {
            if let Some(response) = self.dispatch_control_command(token, request) {
                self.control_server
                    .queue_response(&mut self.event_loop, token, response)?;
            }
        }
        Ok(())
    }

    pub(in crate::native_output::runtime) fn service_cursor_io_completions(
        &mut self,
        wakeup: &NativeWakeup,
    ) -> NativeResult<()> {
        let worker_failed_without_readiness = self
            .cursor_io_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_available());
        if !wakeup.reasons.cursor_io_worker() && !worker_failed_without_readiness {
            return Ok(());
        }
        let terminal_readiness = wakeup.cursor_io_events.iter().any(|event| {
            event.flags & (libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0
        });
        let (notification_error, completion, worker_unavailable) = {
            let Some(worker) = self.cursor_io_worker.as_ref() else {
                return Ok(());
            };
            let notification_error = worker.drain_notification().err();
            let completion = worker.try_completion();
            (notification_error, completion, !worker.is_available())
        };
        if notification_error.is_some() {
            self.cursor_manager.note_worker_notification_failure();
        }
        let mut terminal_failure =
            terminal_readiness || worker_unavailable || notification_error.is_some();
        if let Some(completion) = completion {
            let Some(pending) = self.pending_cursor_job.take() else {
                self.cursor_manager.note_stale_client_completion();
                if terminal_failure {
                    self.disable_cursor_io_worker();
                }
                return Ok(());
            };
            if completion.job_id != pending.job_id {
                self.cursor_manager.note_stale_client_completion();
            } else {
                let response = match completion.result {
                    Ok(prepared) => {
                        let change = self.cursor_manager.publish_prepared(prepared);
                        self.publish_cursor_change(change);
                        cursor_snapshot_response(self, pending.request_id)
                    }
                    Err(error) => {
                        terminal_failure |= matches!(
                            error,
                            CursorIoError::WorkerPanicked | CursorIoError::WorkerUnavailable
                        );
                        self.cursor_manager.note_worker_error(error);
                        cursor_failure(pending.request_id, map_cursor_io_error(error))
                    }
                };
                if !self.control_server.has_client(pending.token) {
                    self.cursor_manager.note_stale_client_completion();
                }
                self.control_server.queue_response(
                    &mut self.event_loop,
                    pending.token,
                    response,
                )?;
            }
        } else if terminal_failure && let Some(pending) = self.pending_cursor_job.take() {
            self.cursor_manager
                .note_worker_error(CursorIoError::WorkerUnavailable);
            let response = ControlResponse::failure(
                pending.request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            );
            if !self.control_server.has_client(pending.token) {
                self.cursor_manager.note_stale_client_completion();
            }
            self.control_server
                .queue_response(&mut self.event_loop, pending.token, response)?;
        }
        if terminal_failure {
            self.disable_cursor_io_worker();
        }
        Ok(())
    }

    fn disable_cursor_io_worker(&mut self) {
        if let Some(token) = self.cursor_io_worker_reactor_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        self.cursor_io_worker.take();
    }
}
