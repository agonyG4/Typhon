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
        let outputs: Vec<_> = std::iter::once(&self.head)
            .chain(self.parked_heads.iter())
            .filter(|head| !head.scanout_destroyed)
            .map(|head| self.control_output_snapshot(head))
            .collect();
        OutputListSnapshot {
            total: u32::try_from(outputs.len()).unwrap_or(u32::MAX),
            outputs,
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
        self.direct_scanout_state_for(&self.head)
    }

    fn direct_scanout_state_for(
        &self,
        head: &super::super::output_head::OutputHead,
    ) -> FeatureState {
        crate::native_output::scanout::direct_scanout_feature_state(
            self.direct_scanout_preference.enabled(),
            head.scanout_destroyed,
            head.presented_planes
                .primary
                .is_some_and(PresentedPrimaryAssignment::is_direct),
            matches!(
                &*head.scanout,
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(_)
            ),
            head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker,
            head.kms_commit_worker.is_some(),
            head.kms_commit_worker
                .as_ref()
                .is_some_and(|worker| worker.fatal_reason().is_none()),
            self.session.permits_output(),
        )
    }

    fn control_output_snapshot(
        &self,
        head: &super::super::output_head::OutputHead,
    ) -> OutputSnapshot {
        let direct_state = self.direct_scanout_state_for(head);
        let primary = head.output_id == self.head.output_id;
        // The existing mode-configuration transaction API is primary-only;
        // advertise just the supported per-head VRR mutation for other heads.
        let mode_supported = primary && self.mode_selection_supported();
        let (x, y, _, _) = self
            .server
            .logical_output_rect(head.output_id)
            .unwrap_or_default();
        OutputSnapshot {
            id: format!("output-{}", head.output_id.get()),
            name: head.output_capabilities.connector_name.clone(),
            make: None,
            model: None,
            serial: None,
            enabled: !head.scanout_destroyed,
            current_mode: (!head.scanout_destroyed).then_some(ModeSnapshot {
                id: head.target.mode_id,
                width: head.target.width,
                height: head.target.height,
                refresh_millihz: head.output_refresh_rate.refresh_millihz(),
            }),
            physical_size_mm: head.output_capabilities.physical_size_mm.clone(),
            configuration_generation: head.output_configuration_generation.get(),
            scale_milli: head.target.scale_milli,
            transform: head.target.transform,
            color_depth_bits: head.target.color_depth.bits(),
            mutation_capabilities: OutputMutationCapabilitiesSnapshot {
                mode_selection_supported: mode_supported,
                color_depth_bits: if mode_supported {
                    head.scanout
                        .supported_color_depths()
                        .into_iter()
                        .map(OutputColorDepth::bits)
                        .collect()
                } else {
                    vec![head.target.color_depth.bits()]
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
                vrr_mutation_supported: head.kms_backend.atomic_vrr_capable(),
            },
            position: PositionSnapshot { x, y },
            focused: self.server.focused_output() == Some(head.output_id),
            backend: head.kms_backend.effective_kind().as_str().to_string(),
            vrr: FeatureStateSnapshot {
                state: runtime_vrr_feature_state(
                    head.kms_backend.atomic_vrr_capable(),
                    head.confirmed_kms_presentation
                        .vrr_request_confirmed_for(head.output_epoch.get()),
                ),
            },
            direct_scanout: FeatureStateSnapshot {
                state: direct_state,
            },
            modes: head.output_capabilities.modes.clone(),
            modes_truncated: head.output_capabilities.modes_truncated,
        }
    }
}
