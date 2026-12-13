use super::*;
use crate::native_output::output::ConnectorInventoryEntry;

/// A sink plugged into a connector the runtime drives no head for (attached
/// after startup, or with secondary heads off) is still a screen the user
/// sees on their desk. It is listed as a disabled output with nothing to
/// mutate, under its own `connector-` id so no output request can reach it.
pub(super) fn undriven_connector_snapshots<'a>(
    connected: impl Iterator<Item = &'a ConnectorInventoryEntry>,
    driven: &[u32],
) -> Vec<OutputSnapshot> {
    connected
        .filter(|entry| !driven.contains(&entry.connector_id))
        .map(|entry| {
            let (width_mm, height_mm) = entry.physical_size_mm;
            OutputSnapshot {
                id: format!("connector-{}", entry.connector_id),
                name: entry.name.clone(),
                make: None,
                model: None,
                serial: None,
                enabled: false,
                current_mode: None,
                physical_size_mm: (width_mm > 0 && height_mm > 0)
                    .then_some(oblivion_one::control_snapshots::PhysicalSizeSnapshot { width_mm, height_mm }),
                configuration_generation: OutputConfigurationGeneration::initial().get(),
                scale_milli: 1000,
                transform: OutputTransformSnapshot::Normal,
                color_depth_bits: 8,
                mutation_capabilities: OutputMutationCapabilitiesSnapshot {
                    mode_selection_supported: false,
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
                    color_depth_bits: vec![8],
                },
                position: PositionSnapshot { x: 0, y: 0 },
                focused: false,
                backend: String::from("none"),
                vrr: FeatureStateSnapshot {
                    state: FeatureState::Unavailable,
                },
                direct_scanout: FeatureStateSnapshot {
                    state: FeatureState::Unavailable,
                },
                modes: entry.modes.clone(),
                modes_truncated: entry.modes_truncated,
            }
        })
        .collect()
}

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
        let heads: Vec<_> = std::iter::once(&self.head)
            .chain(self.parked_heads.iter())
            .filter(|head| !head.scanout_destroyed)
            .collect();
        let driven: Vec<u32> = heads.iter().map(|head| head.target.connector_id).collect();
        let mut outputs: Vec<_> = heads
            .into_iter()
            .map(|head| self.control_output_snapshot(head))
            .collect();
        outputs.extend(undriven_connector_snapshots(
            self.output_hotplug.connected_connectors(),
            &driven,
        ));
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

#[cfg(test)]
mod undriven_connector_tests {
    use super::*;

    fn connector(connector_id: u32, name: &str) -> ConnectorInventoryEntry {
        ConnectorInventoryEntry {
            connector_id,
            name: name.to_owned(),
            connected: true,
            physical_size_mm: (1600, 900),
            preferred_mode: Some((3840, 2160, 60_000)),
            mode_count: 1,
            modes: vec![OutputModeSnapshot {
                id: 1,
                width: 3840,
                height: 2160,
                refresh_millihz: 60_000,
                preferred: true,
                interlaced: false,
            }],
            modes_truncated: false,
        }
    }

    #[test]
    fn a_tv_plugged_in_without_a_head_is_listed_as_a_disabled_output() {
        let inventory = [connector(779, "DP-1"), connector(783, "HDMI-A-2")];
        let outputs = undriven_connector_snapshots(inventory.iter(), &[779]);

        assert_eq!(outputs.len(), 1);
        let tv = &outputs[0];
        assert_eq!(tv.id, "connector-783");
        assert_eq!(tv.name, "HDMI-A-2");
        assert!(!tv.enabled);
        assert!(tv.current_mode.is_none());
        assert_eq!(tv.modes.len(), 1);
        assert!(tv.modes[0].preferred);
        let capabilities = &tv.mutation_capabilities;
        assert!(!capabilities.mode_selection_supported);
        assert!(!capabilities.enable_disable_supported);
        assert!(!capabilities.vrr_mutation_supported);
        // Clients reject a generation of zero or an empty depth list, and
        // with them the whole output list.
        assert!(tv.configuration_generation > 0);
        assert_eq!(capabilities.color_depth_bits, vec![tv.color_depth_bits]);
        // The snapshot must survive the strict protocol decoder.
        let value = serde_json::to_value(OutputListSnapshot {
            total: 1,
            outputs,
            truncated: false,
            transaction: None,
        })
        .unwrap();
        assert!(serde_json::from_value::<OutputListSnapshot>(value).is_ok());
    }

    #[test]
    fn driven_connectors_are_not_listed_twice() {
        let inventory = [connector(779, "DP-1"), connector(783, "HDMI-A-2")];
        assert!(undriven_connector_snapshots(inventory.iter(), &[779, 783]).is_empty());
    }
}
