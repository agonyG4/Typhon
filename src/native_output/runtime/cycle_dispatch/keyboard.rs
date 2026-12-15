use super::*;

impl NativeRuntime {
    pub(in crate::native_output::runtime) fn service_keyboard_persistence_completions(
        &mut self,
        wakeup: &NativeWakeup,
    ) -> NativeResult<()> {
        let worker_failed_without_readiness = self
            .keyboard_persistence_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_available());
        let worker_ready = wakeup.reasons.keyboard_persistence_worker()
            || !wakeup.keyboard_persistence_events.is_empty()
            || worker_failed_without_readiness;
        if worker_ready {
            let terminal_readiness = wakeup.keyboard_persistence_events.iter().any(|event| {
                event.flags & (libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0
            });
            let (notification_error, completion, worker_unavailable) = {
                let Some(worker) = self.keyboard_persistence_worker.as_ref() else {
                    return self.try_commit_keyboard_configuration();
                };
                let notification_error = worker.drain_notification().err();
                let completion = worker.try_completion();
                (notification_error, completion, !worker.is_available())
            };
            let terminal_failure =
                terminal_readiness || worker_unavailable || notification_error.is_some();
            if let Some(completion) = completion {
                if self
                    .pending_keyboard_job
                    .as_ref()
                    .is_none_or(|pending| pending.job_id != completion.job_id)
                {
                    // A completion from an abandoned job cannot affect the active transaction.
                    if terminal_failure {
                        self.disable_keyboard_persistence_worker();
                    }
                    return self.try_commit_keyboard_configuration();
                }
                match completion.result {
                    Ok(()) => {
                        if self.server.mark_keyboard_configuration_persisted().is_err() {
                            self.fail_keyboard_configuration(
                                ControlErrorCode::Internal,
                                "keyboard configuration persistence acknowledgement failed",
                                "keyboard_configuration_internal",
                            )?;
                        }
                    }
                    Err(error) => {
                        self.server.abort_keyboard_configuration();
                        let pending = self
                            .pending_keyboard_job
                            .take()
                            .expect("keyboard completion had a pending job");
                        let mut response = ControlResponse::failure(
                            pending.request_id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        );
                        if let Some(response_error) = response.error.as_mut() {
                            response_error.detail = Some("keyboard_persistence_failed".to_string());
                        }
                        self.queue_keyboard_response_if_connected(pending.token, response)?;
                    }
                }
                self.try_commit_keyboard_configuration()?;
            } else if terminal_failure && self.pending_keyboard_job.is_some() {
                self.server.abort_keyboard_configuration();
                let pending = self
                    .pending_keyboard_job
                    .take()
                    .expect("keyboard pending job checked above");
                let response = ControlResponse::failure(
                    pending.request_id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "keyboard configuration persistence unavailable",
                    )
                    .with_detail("keyboard_persistence_unavailable"),
                );
                self.queue_keyboard_response_if_connected(pending.token, response)?;
            }
            if terminal_failure {
                self.disable_keyboard_persistence_worker();
            }
        }
        self.try_commit_keyboard_configuration()
    }

    fn try_commit_keyboard_configuration(&mut self) -> NativeResult<()> {
        let should_commit = self.pending_keyboard_job.is_some()
            && self.server.keyboard_configuration_pending_is_persisted()
            && self.server.keyboard_reconfiguration_is_quiescent();
        if !should_commit {
            return Ok(());
        }
        let pending = self
            .pending_keyboard_job
            .take()
            .expect("keyboard commit readiness checked above");
        let response = match self.server.commit_keyboard_configuration() {
            Ok(mutation) => {
                self.input_devices
                    .set_keyboard_leds(self.server.keyboard_leds());
                if mutation.repeat_changed {
                    let configuration = &mutation.snapshot.configuration;
                    self.input_state.update_keyboard_repeat_config(
                        KeyboardRepeatConfig::new(
                            configuration.repeat_rate,
                            configuration.repeat_delay,
                        ),
                        monotonic_now_ns()?,
                    );
                }
                match serde_json::to_value(mutation.snapshot) {
                    Ok(snapshot) => ControlResponse::success(pending.request_id, snapshot),
                    Err(_) => ControlResponse::failure(
                        pending.request_id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "keyboard configuration snapshot serialization failed",
                        ),
                    ),
                }
            }
            Err(error) => {
                self.server.abort_keyboard_configuration();
                keyboard_configuration_failure(pending.request_id, error)
            }
        };
        self.queue_keyboard_response_if_connected(pending.token, response)
    }

    fn queue_keyboard_response_if_connected(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        response: ControlResponse,
    ) -> NativeResult<()> {
        if self.control_server.has_client(token) {
            self.control_server
                .queue_response(&mut self.event_loop, token, response)?;
        }
        Ok(())
    }

    fn fail_keyboard_configuration(
        &mut self,
        code: ControlErrorCode,
        message: &'static str,
        detail: &'static str,
    ) -> NativeResult<()> {
        self.server.abort_keyboard_configuration();
        let Some(pending) = self.pending_keyboard_job.take() else {
            return Ok(());
        };
        let mut response =
            ControlResponse::failure(pending.request_id, ControlError::new(code, message));
        if let Some(error) = response.error.as_mut() {
            error.detail = Some(detail.to_string());
        }
        self.queue_keyboard_response_if_connected(pending.token, response)
    }

    fn disable_keyboard_persistence_worker(&mut self) {
        if let Some(token) = self.keyboard_persistence_worker_reactor_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        self.keyboard_persistence_worker.take();
    }

    pub(super) fn keyboard_configuration_snapshot_response(
        &mut self,
        request_id: u64,
    ) -> ControlResponse {
        match self.server.keyboard_configuration_snapshot() {
            Ok(snapshot) => match serde_json::to_value(snapshot) {
                Ok(snapshot) => ControlResponse::success(request_id, snapshot),
                Err(_) => ControlResponse::failure(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "keyboard configuration snapshot serialization failed",
                    ),
                ),
            },
            Err(error) => keyboard_configuration_failure(request_id, error),
        }
    }

    pub(super) fn queue_keyboard_configuration(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        configuration: oblivion_one::compositor::KeyboardConfig,
    ) -> Option<ControlResponse> {
        if self.pending_keyboard_job.is_some() || self.server.keyboard_configuration_pending() {
            return Some(keyboard_configuration_failure(
                request_id,
                oblivion_one::compositor::KeyboardConfigurationControlError::Busy,
            ));
        }
        let preparation = match self
            .server
            .prepare_keyboard_configuration(configuration.clone())
        {
            Ok(preparation) => preparation,
            Err(error) => return Some(keyboard_configuration_failure(request_id, error)),
        };
        if matches!(
            preparation,
            oblivion_one::compositor::KeyboardConfigurationPreparation::NoOp
        ) {
            return Some(self.keyboard_configuration_snapshot_response(request_id));
        }
        let Some(worker) = self.keyboard_persistence_worker.as_ref() else {
            self.server.abort_keyboard_configuration();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "keyboard configuration persistence unavailable",
                )
                .with_detail("keyboard_persistence_unavailable"),
            ));
        };
        let job_id = oblivion_one::keyboard_persistence::KeyboardJobId(self.next_keyboard_job_id);
        self.next_keyboard_job_id = self.next_keyboard_job_id.saturating_add(1);
        if let Err(error) = worker.submit(
            oblivion_one::keyboard_persistence::KeyboardPersistenceOperation::Write {
                job_id,
                configuration,
            },
        ) {
            self.server.abort_keyboard_configuration();
            let (message, detail) = match error {
                oblivion_one::keyboard_persistence::KeyboardPersistenceSubmitError::Busy => (
                    "keyboard configuration persistence is busy",
                    "keyboard_persistence_busy",
                ),
                oblivion_one::keyboard_persistence::KeyboardPersistenceSubmitError::Unavailable => {
                    (
                        "keyboard configuration persistence unavailable",
                        "keyboard_persistence_unavailable",
                    )
                }
            };
            let mut response = ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, message),
            );
            if let Some(error) = response.error.as_mut() {
                error.detail = Some(detail.to_string());
            }
            return Some(response);
        }
        self.pending_keyboard_job = Some(PendingKeyboardJob {
            token,
            request_id,
            job_id,
        });
        None
    }
}
