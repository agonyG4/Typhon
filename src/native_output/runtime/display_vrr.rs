//! `display.vrr.*`: switch the Adaptive Sync policy on a live session.
//!
//! The policy lives in `NativeRuntime::vrr_policy`, which every presentation
//! decision (composited, direct scanout, cadence observation, scheduler
//! candidate) reads per frame. A set therefore only has to persist the value,
//! forget the cadence verdict that was earned under the old policy, and ask
//! every output for a frame: the composited path sees the confirmed KMS state
//! differ from the desired one and renders a full-damage frame that carries
//! the new `VRR_ENABLED` value even on an idle desktop.

use super::*;
use oblivion_one::control::{
    ControlCommand, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use oblivion_one::display_vrr::{
    DisplayVrrStore, VrrPolicySource, display_vrr_snapshot, parse_vrr_policy,
};

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayVrrArgs {
    policy: Option<String>,
}

/// The policy a `display.vrr.set` names, or `None` for a get. `Err` for
/// anything else (a get with arguments, a set without an exact policy).
fn requested_policy(
    command: ControlCommand,
    args: serde_json::Value,
) -> Result<Option<VrrPolicy>, &'static str> {
    let args = serde_json::from_value::<DisplayVrrArgs>(args).map_err(|_| "invalid_arguments")?;
    match (command, args.policy) {
        (ControlCommand::DisplayVrrSet, Some(policy)) => parse_vrr_policy(&policy)
            .map(Some)
            .ok_or("expected_policy_off_auto_or_on"),
        (ControlCommand::DisplayVrrSet, None) => Err("expected_policy_off_auto_or_on"),
        (_, None) => Ok(None),
        (_, Some(_)) => Err("get_takes_no_arguments"),
    }
}

impl NativeRuntime {
    pub(super) fn dispatch_display_vrr_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        let policy = match requested_policy(command, request.args) {
            Ok(policy) => policy,
            Err(detail) => {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::InvalidArgument, "invalid VRR policy")
                        .with_detail(detail),
                );
            }
        };
        if let Some(policy) = policy {
            // Persist first: a policy that would not survive a restart is
            // reported as a failure and not applied, like window.shadow.set.
            if let Err(error) = DisplayVrrStore::from_environment().save(policy) {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "could not save VRR policy")
                        .with_detail(format!("{error:?}")),
                );
            }
            self.apply_vrr_policy(policy);
        }
        match serde_json::to_value(display_vrr_snapshot(
            self.vrr_policy,
            self.vrr_policy_source,
        )) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "VRR policy snapshot failed"),
            ),
        }
    }

    fn apply_vrr_policy(&mut self, policy: VrrPolicy) {
        self.vrr_policy_source = VrrPolicySource::Saved;
        let previous = self.vrr_policy;
        if previous == policy {
            return;
        }
        self.vrr_policy = policy;
        // The desktop cadence gate's verdict was earned under the old policy;
        // start every head over as at startup (gate closed until proven).
        reset_head_vrr_cadence(&mut self.head);
        for head in &mut self.parked_heads {
            reset_head_vrr_cadence(head);
        }
        // Same scene, new physical state: every output must present again.
        self.server.note_output_presentation_policy_change();
        self.queued_redraw_requested = true;
        self.perf.log("native.vrr_policy_change", || {
            vec![
                NativePerfField::str("previous_policy", previous.as_str()),
                NativePerfField::str("configured_policy", policy.as_str()),
                NativePerfField::bool(
                    "atomic_vrr_capable",
                    self.head.kms_backend.atomic_vrr_capable(),
                ),
            ]
        });
        println!("native VRR policy: {} (source: saved)", policy.as_str());
    }
}

fn reset_head_vrr_cadence(head: &mut output_head::OutputHead) {
    head.vrr_cadence.reset_desktop_gate();
    if let NativeScanoutBackend::AtomicEglGbm(explicit) = &mut *head.scanout {
        explicit.set_desktop_vrr_cadence_unstable(head.vrr_cadence.desktop_cadence_unstable());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_requires_exactly_one_wire_policy_and_get_takes_none() {
        let set = |args| requested_policy(ControlCommand::DisplayVrrSet, args);
        let get = |args| requested_policy(ControlCommand::DisplayVrrGet, args);
        assert_eq!(
            set(serde_json::json!({"policy": "off"})),
            Ok(Some(VrrPolicy::Off))
        );
        assert_eq!(
            set(serde_json::json!({"policy": "auto"})),
            Ok(Some(VrrPolicy::Auto))
        );
        assert_eq!(
            set(serde_json::json!({"policy": "on"})),
            Ok(Some(VrrPolicy::On))
        );
        for rejected in [
            serde_json::json!({}),
            serde_json::json!({"policy": "1"}),
            serde_json::json!({"policy": "ON"}),
            serde_json::json!({"policy": null}),
            serde_json::json!({"policy": true}),
            serde_json::json!({"policy": "on", "output": 1}),
        ] {
            assert!(set(rejected.clone()).is_err(), "args {rejected}");
        }
        assert_eq!(get(serde_json::json!({})), Ok(None));
        assert!(get(serde_json::json!({"policy": "on"})).is_err());
        assert!(get(serde_json::json!({"extra": 1})).is_err());
    }
}
