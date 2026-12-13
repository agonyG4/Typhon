use super::planner::CursorServiceOpportunity;
use super::*;

#[cfg(test)]
pub(crate) fn observe_atomic_cursor_output_liveness(
    atomic_cursor: Option<&NativeAtomicCursor>,
    arbitration: &mut NativeCursorOutputArbitration,
    frame_scheduler: &NativeFrameScheduler,
    now_ns: u64,
    cursor_render_mode: NativeCursorRenderMode,
    effective_cursor_visible: bool,
) -> bool {
    observe_atomic_cursor_output_liveness_with_policy(
        atomic_cursor,
        arbitration,
        frame_scheduler,
        now_ns,
        cursor_render_mode,
        effective_cursor_visible,
        NativeCursorSchedulingPolicy::Piggyback,
        None,
    )
}

pub(crate) fn observe_atomic_cursor_output_liveness_with_policy(
    atomic_cursor: Option<&NativeAtomicCursor>,
    arbitration: &mut NativeCursorOutputArbitration,
    frame_scheduler: &NativeFrameScheduler,
    now_ns: u64,
    cursor_render_mode: NativeCursorRenderMode,
    effective_cursor_visible: bool,
    policy: NativeCursorSchedulingPolicy,
    service_opportunity: Option<CursorServiceOpportunity>,
) -> bool {
    let Some(cursor) = atomic_cursor else {
        return false;
    };
    let desired = matches!(
        atomic_cursor_visibility_policy(
            cursor.desired().visible,
            cursor.capability_quarantined(),
            cursor_render_mode,
            effective_cursor_visible,
        ),
        AtomicCursorVisibilityPolicy::HardwareVisible
    )
    .then_some(cursor.desired());
    let needed = if desired.is_some() {
        cursor.needs_output_liveness()
    } else {
        cursor.needs_output_liveness_for(None)
    };
    arbitration.reconcile_hardware_cursor_liveness(needed);
    if !needed {
        return false;
    }
    if policy == NativeCursorSchedulingPolicy::Auto {
        if let Some(opportunity) = service_opportunity {
            arbitration.request_hardware_for_opportunity(
                cursor.desired_epoch(),
                now_ns,
                opportunity,
            );
        } else {
            arbitration.request_hardware_for_planning_retry(
                cursor.desired_epoch(),
                now_ns,
                frame_scheduler.next_refresh_deadline_ns(now_ns),
            );
        }
    } else {
        arbitration.request_hardware(
            cursor.desired_epoch(),
            now_ns,
            frame_scheduler.next_refresh_deadline_ns(now_ns),
        );
    }
    true
}

pub(crate) fn defer_cursor_after_busy(
    arbitration: &mut NativeCursorOutputArbitration,
    scheduler: &mut NativeFrameScheduler,
    now_ns: u64,
    perf: NativePerfLogger,
    reason: &'static str,
) {
    arbitration.note_kms_busy_retry();
    arbitration.set_retry_not_before(scheduler.next_refresh_deadline_ns(now_ns));
    perf.log("native.cursor", || {
        vec![
            NativePerfField::str("event", "deferred"),
            NativePerfField::str("reason", reason),
        ]
    });
}

pub(crate) fn log_client_cursor_path(
    output_id: OutputId,
    perf: NativePerfLogger,
    path: NativeClientCursorPath,
    hardware_eligible: bool,
    direct_active: bool,
    client_cursor: Option<oblivion_one::compositor::ClientCursorRenderState<'_>>,
) {
    perf.log("native.cursor", || {
        let mut fields = vec![
            NativePerfField::str("event", "client_cursor_path"),
            NativePerfField::str(
                "path",
                match path {
                    NativeClientCursorPath::Hidden => "hidden",
                    NativeClientCursorPath::Hardware => "hardware",
                    NativeClientCursorPath::Software => "software",
                },
            ),
            NativePerfField::bool("hardware_eligible", hardware_eligible),
            NativePerfField::bool("direct_active", direct_active),
        ];
        if let Some(client) = client_cursor {
            let key = NativeCursorImageKey::for_surface(
                output_id,
                client.surface,
                client.hotspot_x,
                client.hotspot_y,
            );
            fields.extend([
                NativePerfField::u64("surface_id", u64::from(key.surface_id)),
                NativePerfField::u64("buffer_id", key.buffer_id),
                NativePerfField::u64("commit_sequence", key.commit_sequence),
                NativePerfField::str(
                    "buffer_source",
                    format!("{:?}", client.surface.buffer_source()),
                ),
                NativePerfField::str("buffer_size", format!("{}x{}", key.width, key.height)),
                NativePerfField::str("hotspot", format!("{},{}", key.hotspot_x, key.hotspot_y)),
            ]);
        }
        fields
    });
}

pub(crate) const fn resolve_client_cursor_path(
    active: bool,
    hardware_eligible: bool,
) -> NativeClientCursorPath {
    if !active {
        NativeClientCursorPath::Hidden
    } else if hardware_eligible {
        NativeClientCursorPath::Hardware
    } else {
        NativeClientCursorPath::Software
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeCursorSourceInput {
    pub(crate) interaction_override_active: bool,
    pub(crate) wayland_dnd_active: bool,
    pub(crate) client_explicitly_hidden: bool,
    pub(crate) magnifier_active: bool,
    pub(crate) client_surface_active: bool,
    pub(crate) client_surface_content_active: bool,
    pub(crate) client_shape_active: bool,
    pub(crate) theme_fallback_visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeResolvedCursorSource {
    Hidden,
    Theme,
    Magnifier,
    InteractionOverride,
    WaylandDnd,
    ClientSurface,
    ClientShape,
}

impl NativeResolvedCursorSource {
    pub(crate) const fn legacy_hardware_eligible(self) -> bool {
        matches!(
            self,
            Self::Theme | Self::Magnifier | Self::InteractionOverride | Self::WaylandDnd | Self::ClientShape
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeResolvedCursor {
    pub(crate) source: NativeResolvedCursorSource,
    pub(crate) visible: bool,
}

#[cfg(test)]
pub(crate) const fn resolve_native_cursor_source(
    input: NativeCursorSourceInput,
) -> NativeResolvedCursor {
    // Pointer constraints do not participate in cursor source selection.
    let source = if input.interaction_override_active {
        NativeResolvedCursorSource::InteractionOverride
    } else if input.wayland_dnd_active {
        NativeResolvedCursorSource::WaylandDnd
    } else if input.client_explicitly_hidden {
        NativeResolvedCursorSource::Hidden
    } else if input.magnifier_active {
        NativeResolvedCursorSource::Magnifier
    } else if input.client_surface_active {
        NativeResolvedCursorSource::ClientSurface
    } else if input.client_shape_active {
        NativeResolvedCursorSource::ClientShape
    } else if input.theme_fallback_visible {
        NativeResolvedCursorSource::Theme
    } else {
        NativeResolvedCursorSource::Hidden
    };
    let visible = match source {
        NativeResolvedCursorSource::Hidden => false,
        NativeResolvedCursorSource::ClientSurface => input.client_surface_content_active,
        NativeResolvedCursorSource::WaylandDnd => true,
        NativeResolvedCursorSource::Theme
        | NativeResolvedCursorSource::Magnifier
        | NativeResolvedCursorSource::InteractionOverride
        | NativeResolvedCursorSource::ClientShape => true,
    };
    NativeResolvedCursor { source, visible }
}

/// A single output-local snapshot of the seat's selected cursor.
pub(crate) fn cursor_presentation_for_output<'a>(
    server: &'a OwnCompositorServer,
    input_state: &NativeInputState,
) -> oblivion_one::compositor::CursorPresentation<'a> {
    use oblivion_one::compositor::CursorPresentation;
    if !input_state.cursor_on_output() {
        CursorPresentation::Hidden
    } else {
        server.cursor_presentation()
    }
}

pub(crate) fn resolve_native_cursor_for_server(
    server: &OwnCompositorServer,
    input_state: &NativeInputState,
) -> NativeResolvedCursor {
    resolved_cursor_presentation(cursor_presentation_for_output(server, input_state))
}

pub(crate) fn resolved_cursor_presentation(
    presentation: oblivion_one::compositor::CursorPresentation<'_>,
) -> NativeResolvedCursor {
    use oblivion_one::compositor::CursorPresentation;
    let source = match presentation {
        CursorPresentation::Hidden => NativeResolvedCursorSource::Hidden,
        CursorPresentation::Theme(_) => NativeResolvedCursorSource::Theme,
        CursorPresentation::Magnifier => NativeResolvedCursorSource::Magnifier,
        CursorPresentation::InteractionOverride(_) => NativeResolvedCursorSource::InteractionOverride,
        CursorPresentation::WaylandDnd(_) => NativeResolvedCursorSource::WaylandDnd,
        CursorPresentation::ClientSurface(_) => NativeResolvedCursorSource::ClientSurface,
        CursorPresentation::ClientShape(_) => NativeResolvedCursorSource::ClientShape,
    };
    NativeResolvedCursor { source, visible: source != NativeResolvedCursorSource::Hidden }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AtomicCursorVisibilityPolicy {
    HardwareVisible,
    Hidden,
    UnavailableForDirect,
}

impl AtomicCursorVisibilityPolicy {
    pub(crate) const fn direct_compatible(self, effective_cursor_visible: bool) -> bool {
        !effective_cursor_visible || matches!(self, Self::HardwareVisible)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AtomicCursorSubmissionState<'a> {
    Visible(&'a AtomicCursorVisualState),
    Hidden,
    UnavailableForDirect,
}

impl<'a> AtomicCursorSubmissionState<'a> {
    pub(crate) const fn kms_state(self) -> Option<&'a AtomicCursorVisualState> {
        match self {
            Self::Visible(cursor) => Some(cursor),
            Self::Hidden | Self::UnavailableForDirect => None,
        }
    }

    pub(crate) const fn hardware_usable(self) -> bool {
        matches!(self, Self::Visible(_))
    }
}

pub(crate) fn effective_atomic_cursor_state<'a>(
    cursor: &'a NativeAtomicCursor,
    render_mode: NativeCursorRenderMode,
    effective_cursor_visible: bool,
) -> AtomicCursorSubmissionState<'a> {
    match atomic_cursor_visibility_policy(
        cursor.desired().visible,
        cursor.capability_quarantined(),
        render_mode,
        effective_cursor_visible,
    ) {
        AtomicCursorVisibilityPolicy::HardwareVisible => {
            AtomicCursorSubmissionState::Visible(cursor.desired())
        }
        AtomicCursorVisibilityPolicy::Hidden => AtomicCursorSubmissionState::Hidden,
        AtomicCursorVisibilityPolicy::UnavailableForDirect => {
            AtomicCursorSubmissionState::UnavailableForDirect
        }
    }
}

pub(crate) fn atomic_cursor_visibility_policy(
    desired_visible: bool,
    capability_quarantined: bool,
    render_mode: NativeCursorRenderMode,
    effective_cursor_visible: bool,
) -> AtomicCursorVisibilityPolicy {
    let selection = select_cursor_delivery_mode(CursorModePolicyInput {
        preference: if render_mode == NativeCursorRenderMode::Hardware {
            CursorPreference::Auto
        } else {
            CursorPreference::Software
        },
        visible: effective_cursor_visible && desired_visible,
        hardware_status: if capability_quarantined {
            CursorHardwareStatus::Quarantined
        } else {
            CursorHardwareStatus::Proven
        },
        geometry_valid: true,
        software_allowed: true,
    });
    match selection {
        CursorModeSelection::Hidden => AtomicCursorVisibilityPolicy::Hidden,
        CursorModeSelection::Hardware => AtomicCursorVisibilityPolicy::HardwareVisible,
        CursorModeSelection::Software | CursorModeSelection::Rejected => {
            AtomicCursorVisibilityPolicy::UnavailableForDirect
        }
    }
}

pub(crate) fn synchronize_cursor_state(
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    legacy_cursor: &mut Option<NativeLegacyHardwareCursor>,
    input_state: &NativeInputState,
    atomic_visible: bool,
    legacy_visible: bool,
) -> io::Result<()> {
    let (x, y) = input_state.cursor_position();
    if let Some(cursor) = atomic_cursor.as_mut() {
        cursor.set_position(x, y);
        cursor.set_visible(atomic_visible);
    }
    if let Some(cursor) = legacy_cursor.as_mut() {
        if !legacy_visible {
            cursor.disable()?;
        } else {
            if !cursor.active {
                cursor.enable()?;
            }
            cursor.move_to(x, y)?;
        }
    }
    Ok(())
}

pub(crate) fn synchronize_cursor_state_for_server(
    server: &OwnCompositorServer,
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    legacy_cursor: &mut Option<NativeLegacyHardwareCursor>,
    input_state: &NativeInputState,
) -> io::Result<()> {
    let resolved = resolve_native_cursor_for_server(server, input_state);
    synchronize_cursor_state(
        atomic_cursor,
        legacy_cursor,
        input_state,
        resolved.visible,
        resolved.visible && resolved.source.legacy_hardware_eligible(),
    )
}

pub(crate) fn apply_cursor_position(
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    legacy_cursor: &mut Option<NativeLegacyHardwareCursor>,
    position: Option<(i32, i32)>,
    visible: bool,
    cursor_preference: NativeCursorPreference,
    cursor_render_mode: &mut NativeCursorRenderMode,
    perf: NativePerfLogger,
) -> io::Result<()> {
    let Some((x, y)) = position else {
        return Ok(());
    };
    if let Some(cursor) = atomic_cursor.as_mut() {
        cursor.set_position(x, y);
        cursor.set_visible(visible);
    }
    let Some(cursor) = legacy_cursor.as_mut() else {
        return Ok(());
    };
    if let Err(error) = cursor.move_to(x, y) {
        if cursor_preference == NativeCursorPreference::Hardware {
            return Err(error);
        }
        eprintln!("native cursor: hardware cursor move failed: {error}; using software");
        *legacy_cursor = None;
        *cursor_render_mode = NativeCursorRenderMode::Software;
        perf.log("native.cursor", || {
            vec![
                NativePerfField::str("backend", cursor_render_mode.as_str()),
                NativePerfField::str("policy", cursor_preference.as_str()),
                NativePerfField::str("fallback", "move_failed"),
                NativePerfField::str("error", error.to_string()),
            ]
        });
    }
    Ok(())
}

pub(crate) fn complete_plane_delta_pageflip(
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    pageflip_token: u64,
    generation: u64,
    perf: NativePerfLogger,
) -> io::Result<bool> {
    let is_plane_delta = atomic_cursor.as_ref().is_some_and(|cursor| {
        !cursor.pending_is_primary()
            && cursor
                .pending_token()
                .is_some_and(|token| token.get() == pageflip_token)
    });
    if !is_plane_delta {
        return Ok(false);
    }
    let token = PageFlipToken::new(pageflip_token)
        .ok_or_else(|| io::Error::other("cursor pageflip token is zero"))?;
    atomic_cursor
        .as_mut()
        .expect("cursor token implies cursor owner")
        .complete_submission(token, generation)?;
    perf.log("native.cursor", || {
        vec![
            NativePerfField::str("event", "pageflip_complete"),
            NativePerfField::u64("generation", generation),
            NativePerfField::u64("token", pageflip_token),
        ]
    });
    Ok(true)
}

pub(crate) fn complete_primary_cursor_pageflip(
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    pageflip_token: u64,
    generation: u64,
) -> io::Result<()> {
    if let Some(cursor) = atomic_cursor.as_mut()
        && cursor.pending_is_primary()
        && cursor
            .pending_token()
            .is_some_and(|token| token.get() == pageflip_token)
    {
        cursor.complete_submission(
            PageFlipToken::new(pageflip_token)
                .ok_or_else(|| io::Error::other("pageflip token is zero"))?,
            generation,
        )?;
    }
    Ok(())
}

pub(crate) fn prepare_primary_cursor_pageflip(
    atomic_cursor: &Option<NativeAtomicCursor>,
    pageflip_token: u64,
    generation: u64,
) -> io::Result<bool> {
    let Some(cursor) = atomic_cursor.as_ref() else {
        return Ok(false);
    };
    if !cursor.pending_is_primary()
        || cursor
            .pending_token()
            .is_none_or(|token| token.get() != pageflip_token)
    {
        return Ok(false);
    }
    cursor.prepare_submission_completion(
        PageFlipToken::new(pageflip_token)
            .ok_or_else(|| io::Error::other("cursor pageflip token is zero"))?,
        generation,
    )?;
    Ok(true)
}

pub(crate) fn commit_primary_cursor_pageflip(
    atomic_cursor: &mut Option<NativeAtomicCursor>,
    pageflip_token: u64,
    generation: u64,
) {
    if let Some(cursor) = atomic_cursor.as_mut()
        && cursor.pending_is_primary()
        && cursor
            .pending_token()
            .is_some_and(|token| token.get() == pageflip_token)
    {
        cursor.commit_submission_completion(
            PageFlipToken::new(pageflip_token).expect("prepared cursor pageflip token is nonzero"),
            generation,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_cursor_source_resolver_truth_table() {
        let cases = [
            (
                NativeCursorSourceInput {
                    theme_fallback_visible: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::Theme,
                true,
            ),
            (
                NativeCursorSourceInput::default(),
                NativeResolvedCursorSource::Hidden,
                false,
            ),
            (
                NativeCursorSourceInput {
                    client_shape_active: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::ClientShape,
                true,
            ),
            (
                NativeCursorSourceInput {
                    client_surface_active: true,
                    client_surface_content_active: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::ClientSurface,
                true,
            ),
            (
                NativeCursorSourceInput {
                    client_explicitly_hidden: true,
                    client_shape_active: true,
                    theme_fallback_visible: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::Hidden,
                false,
            ),
            (
                NativeCursorSourceInput {
                    interaction_override_active: true,
                    client_explicitly_hidden: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::InteractionOverride,
                true,
            ),
            (
                NativeCursorSourceInput {
                    interaction_override_active: true,
                    client_shape_active: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::InteractionOverride,
                true,
            ),
            (
                NativeCursorSourceInput {
                    wayland_dnd_active: true,
                    client_explicitly_hidden: true,
                    client_surface_active: true,
                    client_surface_content_active: true,
                    client_shape_active: true,
                    theme_fallback_visible: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::WaylandDnd,
                true,
            ),
            (
                NativeCursorSourceInput {
                    client_surface_active: true,
                    theme_fallback_visible: true,
                    ..Default::default()
                },
                NativeResolvedCursorSource::ClientSurface,
                false,
            ),
        ];

        for (input, expected_source, expected_visible) in cases {
            let resolved = resolve_native_cursor_source(input);
            assert_eq!(resolved.source, expected_source);
            assert_eq!(resolved.visible, expected_visible);
        }
    }

    #[test]
    fn shake_magnifier_owns_visible_cursor_independent_of_theme_fallback() {
        let client = NativeCursorSourceInput {
            client_surface_active: true,
            client_surface_content_active: true,
            ..Default::default()
        };
        assert_eq!(resolve_native_cursor_source(client).source, NativeResolvedCursorSource::ClientSurface);
        let magnified = NativeCursorSourceInput {
            magnifier_active: true,
            client_surface_active: false,
            client_surface_content_active: false,
            ..client
        };
        assert_eq!(resolve_native_cursor_source(magnified), NativeResolvedCursor {
            source: NativeResolvedCursorSource::Magnifier,
            visible: true,
        });
        assert_eq!(resolve_native_cursor_source(client).source, NativeResolvedCursorSource::ClientSurface);
        for input in [
            NativeCursorSourceInput { client_explicitly_hidden: true, ..magnified },
            NativeCursorSourceInput { interaction_override_active: true, ..magnified },
            NativeCursorSourceInput { wayland_dnd_active: true, ..magnified },
        ] {
            assert_ne!(resolve_native_cursor_source(input).source, NativeResolvedCursorSource::Magnifier);
        }
        assert_eq!(resolve_native_cursor_source(NativeCursorSourceInput {
            client_shape_active: true, ..magnified
        }).source, NativeResolvedCursorSource::Magnifier);
    }

    #[test]
    fn legacy_hardware_eligibility_preserves_cursor_source_distinctions() {
        assert!(NativeResolvedCursorSource::Theme.legacy_hardware_eligible());
        assert!(NativeResolvedCursorSource::Magnifier.legacy_hardware_eligible());
        assert!(NativeResolvedCursorSource::ClientShape.legacy_hardware_eligible());
        assert!(NativeResolvedCursorSource::InteractionOverride.legacy_hardware_eligible());
        assert!(NativeResolvedCursorSource::WaylandDnd.legacy_hardware_eligible());
        assert!(!NativeResolvedCursorSource::ClientSurface.legacy_hardware_eligible());
        assert!(!NativeResolvedCursorSource::Hidden.legacy_hardware_eligible());
    }

    #[test]
    fn software_mode_keeps_atomic_cursor_plane_disabled() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, false, NativeCursorRenderMode::Software, true,),
            AtomicCursorVisibilityPolicy::UnavailableForDirect
        );
    }

    #[test]
    fn capability_quarantine_keeps_plane_disabled_after_input_visibility_sync() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, true, NativeCursorRenderMode::Hardware, true,),
            AtomicCursorVisibilityPolicy::UnavailableForDirect
        );
    }

    #[test]
    fn client_cursor_does_not_disable_atomic_plane() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, false, NativeCursorRenderMode::Hardware, true,),
            AtomicCursorVisibilityPolicy::HardwareVisible
        );
    }

    #[test]
    fn primary_submit_uses_effective_hidden_state_in_software_mode() {
        let policy =
            atomic_cursor_visibility_policy(true, false, NativeCursorRenderMode::Software, true);
        assert!(!matches!(
            policy,
            AtomicCursorVisibilityPolicy::HardwareVisible
        ));
    }

    #[test]
    fn direct_test_uses_effective_hidden_state_when_pointer_hidden() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, false, NativeCursorRenderMode::Software, false,),
            AtomicCursorVisibilityPolicy::Hidden
        );
    }

    #[test]
    fn normal_motion_does_not_clear_capability_quarantine() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, true, NativeCursorRenderMode::Hardware, true,),
            AtomicCursorVisibilityPolicy::UnavailableForDirect
        );
    }

    #[test]
    fn new_drm_generation_can_clear_capability_quarantine() {
        assert_eq!(
            atomic_cursor_visibility_policy(true, false, NativeCursorRenderMode::Hardware, true,),
            AtomicCursorVisibilityPolicy::HardwareVisible
        );
    }
}
