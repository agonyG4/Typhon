use std::time::Duration;

use super::super::*;

/// How long a token stays redeemable. Long enough for a cold application start,
/// short enough that a forgotten token cannot take focus much later.
const ACTIVATION_TOKEN_LIFETIME: Duration = Duration::from_secs(30);

fn activation_token_expired(issued_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(issued_at) >= ACTIVATION_TOKEN_LIFETIME
}

impl GlobalDispatch<xdg_activation_v1::XdgActivationV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<xdg_activation_v1::XdgActivationV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<xdg_activation_v1::XdgActivationV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_activation_v1::XdgActivationV1,
        request: xdg_activation_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_activation_v1::Request::GetActivationToken { id } => {
                let token = data_init.init(id, ());
                state.pending_activation_tokens.insert(
                    token.id().protocol_id(),
                    PendingActivationToken {
                        client_id: client.id(),
                        serial: None,
                        surface_id: None,
                        app_id: None,
                    },
                );
                activation_debug_log(|| {
                    format!(
                        "activation_token_create resource={} client={:?}",
                        token.id().protocol_id(),
                        client.id()
                    )
                });
            }
            xdg_activation_v1::Request::Activate { token, surface } => {
                state.activate_surface_with_token(client.id(), token, surface);
            }
            xdg_activation_v1::Request::Destroy => {}
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_activation_v1",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_activation_token_v1::XdgActivationTokenV1,
        request: xdg_activation_token_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let resource_id = resource.id().protocol_id();
        match request {
            xdg_activation_token_v1::Request::SetSerial { serial, seat: _ } => {
                if let Some(token) = state.pending_activation_tokens.get_mut(&resource_id) {
                    token.serial = Some(serial);
                }
            }
            xdg_activation_token_v1::Request::SetAppId { app_id } => {
                if let Some(token) = state.pending_activation_tokens.get_mut(&resource_id) {
                    token.app_id = Some(app_id);
                }
            }
            xdg_activation_token_v1::Request::SetSurface { surface } => {
                if let Some(token) = state.pending_activation_tokens.get_mut(&resource_id) {
                    token.surface_id = Some(compositor_surface_id(&surface));
                }
            }
            xdg_activation_token_v1::Request::Commit => {
                state.commit_activation_token(client.id(), resource);
            }
            xdg_activation_token_v1::Request::Destroy => {
                state.pending_activation_tokens.remove(&resource_id);
            }
            other => {
                let _ = other;
                state.compliance_metrics.note_unhandled_request(
                    "xdg_activation_token_v1",
                    resource.version(),
                    UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive,
                );
            }
        }
    }
}

impl CompositorState {
    pub(in crate::compositor) fn commit_activation_token(
        &mut self,
        client_id: ClientId,
        resource: &xdg_activation_token_v1::XdgActivationTokenV1,
    ) {
        let resource_id = resource.id().protocol_id();
        let Some(pending) = self.pending_activation_tokens.remove(&resource_id) else {
            activation_debug_log(|| {
                format!("activation_reject resource={resource_id} reason=unknown_pending")
            });
            return;
        };
        if pending.client_id != client_id {
            activation_debug_log(|| {
                format!(
                    "activation_reject resource={resource_id} reason=wrong_client client={client_id:?}"
                )
            });
            return;
        }
        if let Some(serial) = pending.serial
            && !self.validate_activation_token_serial(&client_id, serial)
        {
            resource.done(String::new());
            activation_debug_log(|| {
                format!(
                    "activation_reject resource={resource_id} reason=stale_serial serial={serial} invalid_token_sent=true"
                )
            });
            return;
        }
        if let Some(surface_id) = pending.surface_id
            && !self.surface_resources.contains_key(&surface_id)
        {
            activation_debug_log(|| {
                format!(
                    "activation_reject resource={resource_id} reason=dead_source surface={surface_id}"
                )
            });
            return;
        }

        self.next_activation_token_serial = self.next_activation_token_serial.saturating_add(1);
        let generation = self.next_activation_token_serial;
        let token = format!("typhon-activation-{generation}");
        let issuer_focused = self
            .focused_surface
            .as_ref()
            .and_then(Resource::client)
            .is_none_or(|focused| focused.id() == client_id);
        // Long-lived issuers such as the shell hand out tokens nobody redeems.
        let issued_at = Instant::now();
        self.activation_tokens
            .retain(|_, token| !activation_token_expired(token.issued_at, issued_at));
        self.activation_tokens.insert(
            token.clone(),
            ActivationTokenState {
                client_id,
                serial: pending.serial,
                surface_id: pending.surface_id,
                app_id: pending.app_id,
                generation,
                issued_at,
                issuer_focused,
            },
        );
        resource.done(token.clone());
        activation_debug_log(|| {
            format!(
                "activation_token_done resource={resource_id} token={token} generation={generation}"
            )
        });
    }

    pub(in crate::compositor) fn activate_surface_with_token(
        &mut self,
        client_id: ClientId,
        token: String,
        surface: wl_surface::WlSurface,
    ) -> bool {
        let surface_id = compositor_surface_id(&surface);
        let Some(token_state) = self.activation_tokens.remove(&token) else {
            activation_debug_log(|| {
                format!("activation_reject token={token} target={surface_id} reason=unknown")
            });
            return false;
        };
        // A token may be handed to another client (tray item, launched app), but
        // only one issued with a validated input serial carries the user's
        // intent across; without it any client could lend out its own focus.
        let reject_reason = if activation_token_expired(token_state.issued_at, Instant::now()) {
            Some("expired")
        } else if token_state.client_id != client_id && token_state.serial.is_none() {
            Some("no_serial_other_client")
        } else {
            None
        };
        if let Some(reason) = reject_reason {
            activation_debug_log(|| {
                format!(
                    "activation_reject token={token} target={surface_id} reason={reason} generation={}",
                    token_state.generation
                )
            });
            return false;
        }
        // A menu keeps its exclusive keyboard while it fades out, after the
        // entry picked in it already reached the app. The client holding the
        // keyboard passed the user's intent on itself, so the window comes up
        // now and takes focus once that layer lets go.
        let yields_to_target = |layer: u32| {
            token_state.serial.is_some()
                && !self.session_lock.hides_content()
                && self.toplevel_surfaces.contains_key(&surface_id)
                && self
                    .surface_resource_by_id(layer)
                    .and_then(|surface| surface.client())
                    .is_some_and(|holder| holder.id() == token_state.client_id)
        };
        let exclusive_layer = self.active_exclusive_layer_surface_id();
        if exclusive_layer.is_some_and(|layer| !yields_to_target(layer))
            && !self.layer_surfaces.contains_key(&surface_id)
        {
            activation_debug_log(|| {
                format!(
                    "activation_reject token={token} target={surface_id} reason=exclusive_layer_active generation={}",
                    token_state.generation
                )
            });
            return false;
        }

        if self.toplevel_surfaces.contains_key(&surface_id) {
            // A token without an input serial proves no user intent. Honouring
            // it from an unfocused client lets background apps steal focus
            // (Steam's _NET_ACTIVE_WINDOW via xwayland-satellite made fullscreen
            // Wine games lose foreground and minimize themselves).
            if token_state.serial.is_none() && !token_state.issuer_focused {
                activation_debug_log(|| {
                    format!(
                        "activation_reject token={token} target={surface_id} reason=no_serial_unfocused_issuer generation={}",
                        token_state.generation
                    )
                });
                return false;
            }
            // Proven user intent activates like the shell does: it restores a
            // minimized window, shows its workspace and restacks it.
            if token_state.serial.is_some() {
                let activated = self.activate_root_window(surface_id);
                if exclusive_layer.is_some() {
                    self.recompute_layer_keyboard_focus();
                }
                activation_debug_log(|| {
                    format!(
                        "activation_{} token={token} target={surface_id} kind=toplevel-serial generation={}",
                        if activated { "accept" } else { "reject" },
                        token_state.generation
                    )
                });
                return activated;
            }
            if let Some(window_id) = self.window_id_for_surface(surface_id)
                && let Some(owner_id) = self.workspace_owner_window_id(window_id)
                && let Some(special) = self
                    .window(owner_id)
                    .and_then(|window| window.management)
                    .and_then(|management| management.special_workspace())
                && self.workspace_manager.visible_special_workspace() != Some(special)
            {
                if matches!(
                    self.toggle_special_workspace(special),
                    crate::wm::SpecialWorkspaceToggleOutcome::UnknownSpecial { .. }
                ) {
                    activation_debug_log(|| {
                        format!(
                            "activation_reject token={token} target={surface_id} reason=unknown_special generation={}",
                            token_state.generation
                        )
                    });
                    return false;
                }
            }
            self.raise_renderable_surface_tree(surface_id);
            self.focus_surface(surface);
            activation_debug_log(|| {
                format!(
                    "activation_accept token={token} target={surface_id} kind=toplevel generation={}",
                    token_state.generation
                )
            });
            return true;
        }

        if self.layer_surfaces.contains_key(&surface_id) {
            let activated = self.activate_layer_surface_from_activation(surface_id);
            if !activated {
                activation_debug_log(|| {
                    format!(
                        "activation_reject token={token} target={surface_id} reason=ineligible_layer generation={}",
                        token_state.generation
                    )
                });
                return false;
            }
            activation_debug_log(|| {
                format!(
                    "activation_accept token={token} target={surface_id} kind=ondemand-layer accepted={activated} generation={}",
                    token_state.generation
                )
            });
            return activated;
        }

        activation_debug_log(|| {
            format!(
                "activation_reject token={token} target={surface_id} reason=ineligible generation={} source={:?} serial={:?} app_id={:?}",
                token_state.generation,
                token_state.surface_id,
                token_state.serial,
                token_state.app_id
            )
        });
        false
    }
}

fn activation_debug_log(message: impl FnOnce() -> String) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENABLED.get_or_init(|| std::env::var_os("OBLIVION_ONE_FOCUS_DEBUG").is_some()) {
        eprintln!("oblivion-one focus: {}", message());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_tokens_expire_after_their_lifetime() {
        let issued_at = Instant::now();
        assert!(!activation_token_expired(issued_at, issued_at));
        assert!(!activation_token_expired(
            issued_at,
            issued_at + ACTIVATION_TOKEN_LIFETIME - Duration::from_millis(1)
        ));
        assert!(activation_token_expired(
            issued_at,
            issued_at + ACTIVATION_TOKEN_LIFETIME
        ));
    }
}
