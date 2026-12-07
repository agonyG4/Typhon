//! Live Adaptive Sync policy, with a global fallback and independent connector overrides.
use super::*;
use oblivion_one::control::{
    ControlCommand, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use oblivion_one::display_vrr::{
    DisplayVrrStore, OutputVrrStore, VrrPolicySource, display_vrr_snapshot,
    effective_output_vrr_policy, parse_vrr_policy, valid_vrr_connector,
};

#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayVrrArgs {
    policy: Option<String>,
    connector: Option<String>,
    capabilities: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum VrrRequest {
    Get,
    Set(VrrPolicy),
    Inherit,
}

fn requested_policy(
    command: ControlCommand,
    args: serde_json::Value,
) -> Result<(Option<String>, VrrRequest), &'static str> {
    if args.get("capabilities").is_some_and(|v| !v.is_boolean()) {
        return Err("invalid_capabilities");
    }
    if args
        .get("connector")
        .is_some_and(|value| !value.is_string())
    {
        return Err("invalid_connector");
    }
    let args = serde_json::from_value::<DisplayVrrArgs>(args).map_err(|_| "invalid_arguments")?;
    if args
        .connector
        .as_deref()
        .is_some_and(|c| !valid_vrr_connector(c))
    {
        return Err("invalid_connector");
    }
    if args.capabilities.is_some()
        && (command != ControlCommand::DisplayVrrGet || args.connector.is_none()) {
        return Err("capabilities_require_connector_get");
    }
    let action = match (command, args.policy.as_deref()) {
        (ControlCommand::DisplayVrrSet, Some("inherit")) if args.connector.is_some() => {
            VrrRequest::Inherit
        }
        (ControlCommand::DisplayVrrSet, Some(policy)) => {
            VrrRequest::Set(parse_vrr_policy(policy).ok_or("expected_policy_off_auto_or_on")?)
        }
        (ControlCommand::DisplayVrrSet, None) => return Err("expected_policy_off_auto_or_on"),
        (_, None) => VrrRequest::Get,
        (_, Some(_)) => return Err("get_takes_no_policy"),
    };
    Ok((args.connector, action))
}

impl NativeRuntime {
    pub(super) fn effective_head_vrr_policy(&self) -> VrrPolicy {
        effective_output_vrr_policy(
            &self.output_vrr_policies,
            &self.head.output_capabilities.connector_name,
            self.vrr_policy,
            self.vrr_policy_source,
        )
        .0
    }

    fn dispatch_app_vrr_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        use oblivion_one::display_vrr::{AppVrrStore, valid_vrr_app_id};
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Args {
            app_id: String,
            policy: Option<String>,
        }
        let invalid = |detail| {
            ControlResponse::failure(
                request.id,
                ControlError::new(
                    ControlErrorCode::InvalidArgument,
                    "invalid application VRR rule",
                )
                .with_detail(detail),
            )
        };
        let Ok(args) = serde_json::from_value::<Args>(request.args) else {
            return invalid("invalid_arguments");
        };
        if !valid_vrr_app_id(&args.app_id) {
            return invalid("invalid_app_id");
        }
        match (command, args.policy.as_deref()) {
            (ControlCommand::DisplayVrrGet, None) => {}
            (ControlCommand::DisplayVrrSet, Some(value)) => {
                let mut next = self.server.app_vrr_rules().clone();
                if value == "inherit" {
                    next.remove(&args.app_id);
                } else if let Some(policy) = parse_vrr_policy(value) {
                    next.insert(args.app_id.clone(), policy);
                } else {
                    return invalid("expected_policy_off_auto_on_or_inherit");
                }
                if next != *self.server.app_vrr_rules() {
                    if let Err(error) = AppVrrStore::from_environment().save(&next) {
                        return ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "could not save application VRR rule",
                            )
                            .with_detail(format!("{error:?}")),
                        );
                    }
                    self.server.set_app_vrr_rules(next);
                    // Reset predictions obtained under the previous rules.
                    self.head.reset_vrr_cadence(None);
                    for head in &mut self.parked_heads {
                        head.reset_vrr_cadence(None);
                    }
                    self.queued_redraw_requested = true;
                }
            }
            _ => return invalid("invalid_policy_arguments"),
        }
        let rule = self.server.app_vrr_rules().get(&args.app_id).copied();
        let mut snapshot = display_vrr_snapshot(
            rule.unwrap_or(VrrPolicy::Auto),
            if rule.is_some() {
                VrrPolicySource::Saved
            } else {
                VrrPolicySource::Default
            },
        );
        snapshot.app_id = Some(args.app_id);
        snapshot.inherited = Some(rule.is_none());
        match serde_json::to_value(snapshot) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "VRR rule snapshot failed"),
            ),
        }
    }

    pub(super) fn dispatch_display_vrr_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        if request.args.get("appId").is_some() {
            return self.dispatch_app_vrr_command(command, request);
        }
        let include_capabilities = request.args.get("capabilities").and_then(|v| v.as_bool()) == Some(true);
        let (connector, action) = match requested_policy(command, request.args) {
            Ok(value) => value,
            Err(detail) => {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::InvalidArgument, "invalid VRR policy")
                        .with_detail(detail),
                );
            }
        };
        if let Some(connector) = connector {
            let matches = |head: &&super::output_head::OutputHead| {
                head.output_capabilities.connector_name == connector
            };
            if !std::iter::once(&self.head)
                .chain(self.parked_heads.iter())
                .any(|head| matches(&head))
            {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::InvalidArgument, "unknown VRR connector"),
                );
            }
            let previous = effective_output_vrr_policy(
                &self.output_vrr_policies,
                &connector,
                self.vrr_policy,
                self.vrr_policy_source,
            )
            .0;
            if action != VrrRequest::Get {
                let mut next = self.output_vrr_policies.clone();
                match action {
                    VrrRequest::Set(policy) => {
                        next.insert(connector.clone(), policy);
                    }
                    VrrRequest::Inherit => {
                        next.remove(&connector);
                    }
                    VrrRequest::Get => unreachable!(),
                }
                if let Err(error) = OutputVrrStore::from_environment().save(&next) {
                    return ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "could not save output VRR policy",
                        )
                        .with_detail(format!("{error:?}")),
                    );
                }
                self.output_vrr_policies = next;
                let current = effective_output_vrr_policy(
                    &self.output_vrr_policies,
                    &connector,
                    self.vrr_policy,
                    self.vrr_policy_source,
                )
                .0;
                if previous != current {
                    for head in std::iter::once(&mut self.head).chain(self.parked_heads.iter_mut())
                    {
                        if head.output_capabilities.connector_name == connector {
                            head.reset_vrr_cadence(None);
                        }
                    }
                    self.server.note_output_presentation_policy_change();
                    self.queued_redraw_requested = true;
                }
            }
            let head = std::iter::once(&self.head)
                .chain(self.parked_heads.iter())
                .find(matches)
                .expect("connector validated");
            let (policy, source) = effective_output_vrr_policy(
                &self.output_vrr_policies,
                &connector,
                self.vrr_policy,
                self.vrr_policy_source,
            );
            let mut snapshot = display_vrr_snapshot(policy, source);
            snapshot.inherited = Some(!self.output_vrr_policies.contains_key(&connector));
            snapshot.supported = Some(head.kms_backend.atomic_vrr_capable());
            snapshot.active = Some(
                head.confirmed_kms_presentation
                    .vrr_request_confirmed_for(head.output_epoch.get()),
            );
            if include_capabilities {
                let caps = head.kms_backend.refresh_control_capabilities();
                let range = head.vrr_cadence.range();
                snapshot.refresh_control = Some(oblivion_one::control_snapshots::RefreshControlSnapshot {
                    method: caps.method(),
                    explicit_rate_supported: false,
                    passive_signalling_supported: caps.passive_signalling_supported(),
                    active_mode_millihz: range.max_millihz,
                    configured_min_hz: range.min_hz,
                    range_source: range.source.as_str().into(),
                });
            }
            snapshot.connector = Some(connector);
            return match serde_json::to_value(snapshot) {
                Ok(result) => ControlResponse::success(request.id, result),
                Err(_) => ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "VRR policy snapshot failed"),
                ),
            };
        }
        if let VrrRequest::Set(policy) = action {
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
        if self.vrr_policy == policy {
            return;
        }
        self.vrr_policy = policy;
        let mut changed = false;
        for head in std::iter::once(&mut self.head).chain(self.parked_heads.iter_mut()) {
            if !self
                .output_vrr_policies
                .contains_key(&head.output_capabilities.connector_name)
            {
                head.reset_vrr_cadence(None);
                changed = true;
            }
        }
        if changed {
            self.server.note_output_presentation_policy_change();
            self.queued_redraw_requested = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_and_legacy_requests_are_strict() {
        let set = |args| requested_policy(ControlCommand::DisplayVrrSet, args);
        let get = |args| requested_policy(ControlCommand::DisplayVrrGet, args);
        for (name, policy) in [
            ("off", VrrPolicy::Off),
            ("auto", VrrPolicy::Auto),
            ("on", VrrPolicy::On),
        ] {
            assert_eq!(
                set(serde_json::json!({"policy": name})),
                Ok((None, VrrRequest::Set(policy)))
            );
            assert_eq!(
                set(serde_json::json!({"policy": name, "connector": "DP-1"})),
                Ok((Some("DP-1".into()), VrrRequest::Set(policy)))
            );
        }
        assert_eq!(get(serde_json::json!({})), Ok((None, VrrRequest::Get)));
        assert_eq!(
            get(serde_json::json!({"connector": "DP-1"})),
            Ok((Some("DP-1".into()), VrrRequest::Get))
        );
        assert_eq!(
            set(serde_json::json!({"policy": "inherit", "connector": "DP-1"})),
            Ok((Some("DP-1".into()), VrrRequest::Inherit))
        );
        for rejected in [
            serde_json::json!({}),
            serde_json::json!({"policy":"1"}),
            serde_json::json!({"policy":"ON"}),
            serde_json::json!({"policy":null}),
            serde_json::json!({"policy":true}),
            serde_json::json!({"policy":"inherit"}),
            serde_json::json!({"policy":"on","connector":"../DP-1"}),
            serde_json::json!({"policy":"on","output":1}),
        ] {
            assert!(set(rejected).is_err());
        }
        assert!(get(serde_json::json!({"policy":"on"})).is_err());
        assert!(get(serde_json::json!({"extra":1})).is_err());
        assert_eq!(get(serde_json::json!({"connector":"DP-1","capabilities":true})),Ok((Some("DP-1".into()),VrrRequest::Get)));
        for args in [
            serde_json::json!({"capabilities":true}),
            serde_json::json!({"connector":"DP-1","capabilities":null}),
            serde_json::json!({"connector":"DP-1","capabilities":"true"}),
        ] { assert!(get(args).is_err()); }
        assert!(set(serde_json::json!({"connector":"DP-1","policy":"on","capabilities":true})).is_err());
    }
}
