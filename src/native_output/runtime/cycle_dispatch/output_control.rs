use super::*;

impl NativeRuntime {
    pub(in crate::native_output::runtime) fn control_output_list_snapshot(
        &self,
    ) -> OutputListSnapshot {
        let now_ns = oblivion_one::native::event_loop::monotonic_now_ns().unwrap_or(0);
        let transaction = self
            .head
            .output_configuration_transactions
            .active()
            .map(|transaction| {
                let (state, error_code) = match &transaction.phase {
                    OutputConfigurationTransactionPhase::RollbackFailed { error_code } => (
                        OutputTransactionStateSnapshot::RollbackFailed,
                        Some(error_code.clone()),
                    ),
                    OutputConfigurationTransactionPhase::PendingConfirmation => {
                        (OutputTransactionStateSnapshot::PendingConfirmation, None)
                    }
                    OutputConfigurationTransactionPhase::PersistencePending => {
                        (OutputTransactionStateSnapshot::PersistencePending, None)
                    }
                    OutputConfigurationTransactionPhase::RollingBack => {
                        (OutputTransactionStateSnapshot::RollingBack, None)
                    }
                };
                let remaining_ms = self
                    .head
                    .output_configuration_transactions
                    .remaining_ms(now_ns)
                    .unwrap_or(0);
                OutputTransactionSnapshot {
                    id: transaction.id.get(),
                    output_id: transaction.output_id.clone(),
                    state,
                    applied_configuration_generation: transaction.applied_configuration_generation,
                    remaining_ms,
                    error_code,
                }
            });
        OutputListSnapshot {
            outputs: if self.head.scanout_destroyed {
                Vec::new()
            } else {
                vec![self.control_output_snapshot()]
            },
            total: if self.head.scanout_destroyed { 0 } else { 1 },
            truncated: false,
            transaction,
        }
    }

    pub(super) fn dispatch_output_configure(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        value: serde_json::Value,
    ) -> Option<ControlResponse> {
        let args = match serde_json::from_value::<OutputConfigureArgs>(value) {
            Ok(args) => args,
            Err(_) => {
                return Some(output_mutation_rejection(
                    request_id,
                    oblivion_one::control::ControlErrorCode::InvalidArgument,
                    "invalid output configuration request",
                ));
            }
        };
        let output_id = format!("output-{}", self.head.output_id.get());
        let mutation_busy = self.head.pending_output_configuration.is_some()
            || self
                .head
                .output_configuration_transactions
                .active()
                .is_some()
            || !self.head.output_configuration_transactions.can_begin()
            || self.pending_output_persistence.is_some()
            || self.output_persistence_compensation_required;
        let target = match validate_output_configuration_change(
            &args,
            &output_id,
            !self.head.scanout_destroyed,
            self.head.target,
            self.head.output_configuration_generation,
            &self.head.output_capabilities.modes,
            &self.head.output_capabilities.mode_inventory,
            mutation_busy,
            self.mode_selection_supported(),
            &self.head.scanout.supported_color_depths(),
        ) {
            Ok(target) => target,
            Err(error) => {
                return Some(output_mutation_rejection(
                    request_id,
                    error.code,
                    error.message,
                ));
            }
        };
        let Some(target) = target else {
            return Some(
                match serde_json::to_value(self.control_output_list_snapshot()) {
                    Ok(snapshot) => ControlResponse::success(request_id, snapshot),
                    Err(_) => output_mutation_rejection(
                        request_id,
                        ControlErrorCode::Internal,
                        "output snapshot serialization failed",
                    ),
                },
            );
        };
        self.enqueue_temporary_output_configuration(token, request_id, target);
        None
    }

    pub(in crate::native_output::runtime) fn direct_scanout_state(&self) -> FeatureState {
        crate::native_output::scanout::direct_scanout_feature_state(
            self.direct_scanout_preference.enabled(),
            self.head.scanout_destroyed,
            self.head
                .presented_planes
                .primary
                .is_some_and(PresentedPrimaryAssignment::is_direct),
            matches!(
                &*self.head.scanout,
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(_)
            ),
            self.head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker,
            self.head.kms_commit_worker.is_some(),
            self.head
                .kms_commit_worker
                .as_ref()
                .is_some_and(|worker| worker.fatal_reason().is_none()),
            self.session.permits_output(),
        )
    }

    fn control_output_snapshot(&self) -> OutputSnapshot {
        let direct_state = self.direct_scanout_state();
        OutputSnapshot {
            id: format!("output-{}", self.head.output_id.get()),
            name: self.head.output_capabilities.connector_name.clone(),
            make: None,
            model: None,
            serial: None,
            enabled: !self.head.scanout_destroyed,
            current_mode: (!self.head.scanout_destroyed).then_some(ModeSnapshot {
                id: self.head.target.mode_id,
                width: self.head.target.width,
                height: self.head.target.height,
                refresh_millihz: self.head.output_refresh_rate.refresh_millihz(),
            }),
            physical_size_mm: self.head.output_capabilities.physical_size_mm.clone(),
            configuration_generation: self.head.output_configuration_generation.get(),
            scale_milli: self.head.target.scale_milli,
            transform: self.head.target.transform,
            color_depth_bits: self.head.target.color_depth.bits(),
            mutation_capabilities: OutputMutationCapabilitiesSnapshot {
                mode_selection_supported: self.mode_selection_supported(),
                color_depth_bits: if self.mode_selection_supported() {
                    self.head
                        .scanout
                        .supported_color_depths()
                        .into_iter()
                        .map(OutputColorDepth::bits)
                        .collect()
                } else {
                    vec![self.head.target.color_depth.bits()]
                },
                scale: ScaleMutationCapabilitySnapshot {
                    supported: false,
                    min_milli: None,
                    max_milli: None,
                    values_milli: Vec::new(),
                },
                transform: TransformMutationCapabilitySnapshot {
                    supported: false,
                    transforms: Vec::new(),
                },
                enable_disable_supported: false,
                topology_supported: false,
                vrr_mutation_supported: false,
            },
            position: PositionSnapshot { x: 0, y: 0 },
            focused: true,
            backend: self.head.kms_backend.effective_kind().as_str().to_string(),
            vrr: FeatureStateSnapshot {
                state: runtime_vrr_feature_state(
                    self.head.kms_backend.atomic_vrr_capable(),
                    self.head
                        .confirmed_kms_presentation
                        .vrr_request_confirmed_for(self.head.output_epoch.get()),
                ),
            },
            direct_scanout: FeatureStateSnapshot {
                state: direct_state,
            },
            modes: self.head.output_capabilities.modes.clone(),
            modes_truncated: self.head.output_capabilities.modes_truncated,
        }
    }
}
