use super::cursor_cycle::{cursor_presentation_for_output, resolved_cursor_presentation};
use super::*;
use crate::native_output::kms_worker::AttachablePrimary;
use crate::native_output::kms_worker::KmsPrimaryCursorPresentation;
use crate::native_output::presentation::plane::{
    CursorRevision, CursorSource, PresentedCursorDelivery, PresentedCursorState,
};

/// Resolve the compositor cursor image shared by normal presentation and
/// cursor-change publication. Image priority is compositor interaction, live
/// Wayland DnD, client cursor shape, then the compositor's ordinary fallback;
/// the visibility resolver separately applies pointer-lock hiding, preserving
/// the existing move/resize takeover behavior.
pub(super) fn active_cursor_image(
    server: &OwnCompositorServer,
    cursor_manager: &mut oblivion_one::cursor_manager::CursorThemeManager,
) -> std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage> {
    use oblivion_one::compositor::CursorPresentation;
    match server.cursor_presentation() {
        CursorPresentation::Theme(shape) | CursorPresentation::InteractionOverride(shape) =>
            cursor_manager.active_image_for_shape(shape),
        CursorPresentation::ClientShape(shape) | CursorPresentation::WaylandDnd(shape) =>
            cursor_manager.active_image_for_protocol_shape(shape),
        CursorPresentation::Hidden | CursorPresentation::Magnifier | CursorPresentation::ClientSurface(_) =>
            cursor_manager.active_image_for_shape(oblivion_one::cursor_theme::CompositorCursorShape::Pointer),
    }
}

pub(super) fn synchronize_active_cursor_image(
    server: &OwnCompositorServer,
    cursor_manager: &mut oblivion_one::cursor_manager::CursorThemeManager,
    cursor_image: &mut std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    frame_renderer: &mut NativeFrameRenderer,
    scanout: &mut NativeScanoutBackend,
    queued_redraw_requested: &mut bool,
    max_cursor_extent: u32,
) {
    cursor_manager.collect_retired_generations();
    let base = active_cursor_image(server, cursor_manager);
    let image = cursor_manager.presented_frame(base, std::time::Instant::now(), max_cursor_extent);
    if !std::sync::Arc::ptr_eq(cursor_image, &image) {
        *cursor_image = image.clone();
        frame_renderer.set_cursor_image(image.clone());
        scanout.set_cursor_image(image.clone());
        oblivion_one::cursor_theme::install_shared_compositor_cursor(image);
        *queued_redraw_requested = true;
    }
}

/// Largest cursor image (px per side) the active cursor path can show; the
/// shake magnifier never grows the cursor past it.
pub(super) fn hardware_cursor_extent(
    atomic_cursor: Option<&NativeAtomicCursor>,
    legacy_cursor_active: bool,
) -> u32 {
    if let Some(cursor) = atomic_cursor {
        let (width, height) = cursor.buffer_extent();
        width.min(height)
    } else if legacy_cursor_active {
        crate::native_output::NATIVE_HARDWARE_CURSOR_SIZE
    } else {
        oblivion_one::cursor_theme::MAX_CURSOR_SIZE
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_legacy_cursor_for_frame(
    legacy_cursor: &mut Option<NativeLegacyHardwareCursor>,
    kms: &NativeDrmDevice,
    crtc_id: u32,
    cursor_image: &std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    cursor_render_mode: &mut NativeCursorRenderMode,
    cursor_manager: &mut oblivion_one::cursor_manager::CursorThemeManager,
    client_surface_active: bool,
    perf: NativePerfLogger,
) -> NativeResult<()> {
    refresh_legacy_cursor_theme(
        legacy_cursor,
        kms,
        crtc_id,
        cursor_image,
        cursor_render_mode,
        cursor_manager,
        perf,
    )?;
    if client_surface_active && let Some(mut cursor) = legacy_cursor.take() {
        if let Err(error) = cursor.disable() {
            cursor.disarm_drm_cleanup();
            cursor_manager.note_hardware_fallback();
            perf.log("native.cursor", || {
                vec![
                    NativePerfField::str("event", "legacy_client_cursor_disable_failed"),
                    NativePerfField::str("error", error.to_string()),
                ]
            });
        } else {
            *legacy_cursor = Some(cursor);
        }
    }
    Ok(())
}

pub(super) fn resolve_native_cursor_visibility<'a>(
    server: &'a OwnCompositorServer,
    input_state: &NativeInputState,
) -> (
    Option<oblivion_one::compositor::ClientCursorRenderState<'a>>,
    bool,
    bool,
) {
    let presentation = cursor_presentation_for_output(server, input_state);
    let resolved_cursor = resolved_cursor_presentation(presentation);
    let client_cursor = match presentation {
        oblivion_one::compositor::CursorPresentation::ClientSurface(cursor) => Some(cursor),
        _ => None,
    };
    let client_surface_content_active = client_cursor.is_some();
    if server.cursor_reveal_authority().is_some() {
        let (pointer_x, pointer_y) = server.last_pointer_position();
        crate::pointer_debug::cursor_presentation_log_lazy(|| {
            let reveal = server.cursor_reveal_authority();
            let client = client_cursor.map(|client| {
                (
                    client.surface.surface_id,
                    client.surface.buffer_id().get(),
                    client.surface.commit_sequence.0,
                    client.logical_x,
                    client.logical_y,
                    client.surface.x,
                    client.surface.y,
                    client.hotspot_x,
                    client.hotspot_y,
                    client
                        .logical_x
                        .saturating_add(client.surface.x)
                        .saturating_add(client.hotspot_x),
                    client
                        .logical_y
                        .saturating_add(client.surface.y)
                        .saturating_add(client.hotspot_y),
                )
            });
            format!(
                "event=cursor_source_resolved constraint={}/{} source={:?} cursor_visible={} logical_pointer=({},{}) client_surface_content_active={} client_surface_active={} client_cursor_explicitly_hidden={} interaction_override_active={} theme_fallback_visible={} client_surface={:?}",
                reveal.map_or(0, |reveal| reveal.constraint.constraint_id),
                reveal.map_or(0, |reveal| reveal.constraint.generation),
                resolved_cursor.source,
                resolved_cursor.visible,
                pointer_x,
                pointer_y,
                client_surface_content_active,
                server.client_cursor_surface_active(),
                server.client_cursor_explicitly_hidden(),
                server.interaction_cursor_override_active(),
                input_state.theme_fallback_visible(),
                client
            )
        });
    }
    (
        client_cursor,
        client_surface_content_active,
        resolved_cursor.visible,
    )
}

pub(super) fn refresh_legacy_cursor_theme(
    legacy_cursor: &mut Option<NativeLegacyHardwareCursor>,
    kms: &NativeDrmDevice,
    crtc_id: u32,
    cursor_image: &std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    cursor_render_mode: &mut NativeCursorRenderMode,
    cursor_manager: &mut oblivion_one::cursor_manager::CursorThemeManager,
    perf: NativePerfLogger,
) -> NativeResult<()> {
    let Some(legacy) = legacy_cursor.as_ref() else {
        return Ok(());
    };
    if legacy.matches_image(cursor_image) {
        return Ok(());
    }
    match NativeLegacyHardwareCursor::create(kms.file(), crtc_id, cursor_image) {
        Ok(replacement) => {
            if let Some(mut previous) = legacy_cursor.replace(replacement)
                && previous.active
                && let Err(error) = previous.disable()
            {
                previous.disarm_drm_cleanup();
                *legacy_cursor = None;
                *cursor_render_mode = NativeCursorRenderMode::Software;
                cursor_manager.note_hardware_fallback();
                perf.log("native.cursor", || {
                    vec![
                        NativePerfField::str("event", "legacy_cursor_disable_failed"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
                return Ok(());
            }
            *cursor_render_mode = NativeCursorRenderMode::Hardware;
        }
        Err(error) => {
            let _ = legacy_cursor.take();
            *cursor_render_mode = NativeCursorRenderMode::Software;
            cursor_manager.note_hardware_fallback();
            perf.log("native.cursor", || {
                vec![
                    NativePerfField::str("event", "legacy_theme_replace_failed"),
                    NativePerfField::str("error", error.to_string()),
                ]
            });
        }
    }
    Ok(())
}

pub(super) fn cursor_dmabuf_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("TYPHON_CURSOR_DMABUF").is_none_or(|v| v == "1"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_cursor_image(
    cursor: &mut NativeAtomicCursor,
    theme_image: &std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    theme_generation: u64,
    client_cursor: Option<oblivion_one::compositor::ClientCursorRenderState<'_>>,
    kms: &NativeDrmDevice,
    input_state: &NativeInputState,
    cursor_manager: &mut oblivion_one::cursor_manager::CursorThemeManager,
    perf: NativePerfLogger,
    server: &OwnCompositorServer,
    scanout: &mut NativeScanoutBackend,
    allow_dmabuf: bool,
) -> bool {
    // Leave the imported state before any path that cannot carry its fence.
    if !allow_dmabuf || !cursor.dmabuf_import_allowed() {
        cursor.detach_imported_desired();
    }
    if let Some(client) = client_cursor {
        let source_key = NativeCursorImageKey::for_surface_at_output_scale_for_output(
            cursor.output_id,
            client.surface,
            client.hotspot_x,
            client.hotspot_y,
            cursor.output_scale_milli(),
        );
        let image_ready = if cursor.client_image_failure_matches(source_key) {
            false
        } else if cursor.client_image_matches(source_key) {
            true
        } else if let Some(image) = client_cursor_image(
            client.surface,
            client.hotspot_x,
            client.hotspot_y,
            cursor.output_scale(),
        ) {
            match cursor.replace_image(kms.file(), image, source_key) {
                Ok(()) => true,
                Err(_) => {
                    cursor.note_client_image_failure(source_key);
                    false
                }
            }
        } else if !allow_dmabuf || !cursor.dmabuf_import_allowed() {
            cursor.detach_imported_desired();
            false
        } else {
            let result = if let NativeScanoutBackend::AtomicEglGbm(explicit) = scanout {
                cursor.qualify_client_dmabuf(client.surface, (client.hotspot_x, client.hotspot_y))
                    .map_err(|reason| io::Error::other(reason.as_str()))
                    .and_then(|candidate| explicit.prepare_cursor_dmabuf(server, client.surface, source_key, candidate))
                    .and_then(|prepared| cursor.install_imported_cursor(prepared))
            } else {
                Err(io::Error::other("cursor DMA-BUF path unavailable"))
            };
            let imported = result.is_ok();
            if !imported {
                cursor.detach_imported_desired();
                cursor.note_client_image_failure(source_key);
            }
            perf.log("native.cursor", || vec![
                NativePerfField::str("event", "dmabuf_selection"),
                NativePerfField::str("result", if imported { "imported" } else { "software_client" }),
                NativePerfField::str("reason", result.as_ref().err().map_or_else(String::new, |error| error.to_string())),
            ]);
            imported
        };
        if !image_ready {
            cursor.detach_imported_desired();
        }
        if image_ready {
            let x = oblivion_one::compositor::scale_logical_coordinate(
                client
                    .logical_x
                    .saturating_add(client.surface.x)
                    .saturating_add(client.hotspot_x),
                cursor.output_scale(),
            );
            let y = oblivion_one::compositor::scale_logical_coordinate(
                client
                    .logical_y
                    .saturating_add(client.surface.y)
                    .saturating_add(client.hotspot_y),
                cursor.output_scale(),
            );
            cursor.set_position(x, y);
        }
        image_ready
    } else {
        cursor.detach_imported_desired();
        let mut theme_image_ready = cursor.theme_image_matches(theme_image);
        if !theme_image_ready {
            if let Err(error) =
                cursor.replace_theme_image(kms.file(), theme_image.clone(), theme_generation)
            {
                cursor_manager.note_hardware_fallback();
                perf.log("native.cursor", || {
                    vec![
                        NativePerfField::str("event", "theme_replace_failed"),
                        NativePerfField::str("error", error.to_string()),
                    ]
                });
                theme_image_ready = false;
            } else {
                theme_image_ready = true;
            }
        }
        if theme_image_ready
            && !cursor.using_theme_image()
            && let Err(error) = cursor.restore_theme_image(kms.file())
        {
            theme_image_ready = false;
            perf.log("native.cursor", || {
                vec![
                    NativePerfField::str("event", "theme_restore_failed"),
                    NativePerfField::str("error", error.to_string()),
                ]
            });
        }
        let (x, y) = input_state.cursor_position();
        cursor.set_position(x, y);
        theme_image_ready
    }
}

pub(super) struct CursorPolicyContext<'a> {
    pub(super) cursor: &'a mut NativeAtomicCursor,
    pub(super) cursor_visible: bool,
    pub(super) cursor_image_ready: bool,
    pub(super) output_width: u32,
    pub(super) output_height: u32,
    pub(super) cursor_preference: NativeCursorPreference,
    pub(super) cursor_scheduling_policy: NativeCursorSchedulingPolicy,
    pub(super) presented_primary: Option<PresentedPrimaryAssignment>,
    pub(super) predictive_triple_active: bool,
    pub(super) client_surface_content_active: bool,
    pub(super) cursor_render_mode: &'a mut NativeCursorRenderMode,
    pub(super) last_client_cursor_damage: &'a mut Option<NativeClientCursorDamageState>,
}

pub(super) struct RuntimePlanePlan {
    pub(super) decision: PlaneSchedulingDecision,
    pub(super) delta_class: CursorDeltaClass,
    pub(super) desired_hardware_state: Option<AtomicCursorVisualState>,
    pub(super) render_mode: NativeCursorRenderMode,
    pub(super) attachable_primary: Option<AttachablePrimary>,
    pub(super) primary_cursor_presentation: KmsPrimaryCursorPresentation,
}

pub(super) fn cursor_reveal_trace_snapshot(
    server: &OwnCompositorServer,
    state: &AtomicCursorVisualState,
    cursor_epoch: Option<u64>,
    revision: Option<CursorRevision>,
    delivery: PresentedCursorDelivery,
    source: Option<CursorSource>,
) -> Option<CursorRevealTraceSnapshot> {
    if !crate::pointer_debug::cursor_presentation_trace_enabled() {
        return None;
    }
    let authority = server.cursor_reveal_authority()?;
    Some(CursorRevealTraceSnapshot::from_atomic(
        authority,
        cursor_epoch,
        revision,
        delivery,
        state,
        source,
    ))
}

pub(super) fn cursor_reveal_trace_snapshot_from_presented(
    server: &OwnCompositorServer,
    state: PresentedCursorState,
    cursor_epoch: Option<u64>,
) -> Option<CursorRevealTraceSnapshot> {
    if !crate::pointer_debug::cursor_presentation_trace_enabled() {
        return None;
    }
    let authority = server.cursor_reveal_authority()?;
    Some(CursorRevealTraceSnapshot::from_presented(
        authority,
        cursor_epoch,
        state,
    ))
}

pub(super) fn cursor_source_for_trace(cursor: &NativeAtomicCursor) -> CursorSource {
    if cursor.client_source_key().is_some() {
        CursorSource::Client
    } else {
        CursorSource::Theme
    }
}

pub(super) fn frozen_cursor_trace_for_render(
    server: &OwnCompositorServer,
    cursor: Option<&NativeAtomicCursor>,
    effective_cursor: Option<&AtomicCursorVisualState>,
    primary_cursor_presentation: KmsPrimaryCursorPresentation,
    cursor_epoch: u64,
    cursor_delivery: PresentedCursorDelivery,
) -> Option<CursorRevealTraceSnapshot> {
    if !crate::pointer_debug::cursor_presentation_trace_enabled() {
        return None;
    }
    let authority = server.cursor_reveal_authority()?;
    match primary_cursor_presentation {
        KmsPrimaryCursorPresentation::Promote(state) => Some(
            CursorRevealTraceSnapshot::from_presented(authority, Some(cursor_epoch), state),
        ),
        KmsPrimaryCursorPresentation::Preserve => {
            let state = effective_cursor?;
            Some(CursorRevealTraceSnapshot::from_atomic(
                authority,
                Some(cursor_epoch),
                cursor.map(NativeAtomicCursor::desired_revision),
                cursor_delivery,
                state,
                cursor.map(cursor_source_for_trace),
            ))
        }
    }
}

pub(super) fn trace_cursor_plane_plan(
    server: &OwnCompositorServer,
    cursor: &NativeAtomicCursor,
    plan: &RuntimePlanePlan,
    presented_cursor: crate::native_output::presentation::plane::PresentedCursorState,
    atomic_commit_pending: bool,
) {
    if server.cursor_reveal_authority().is_none() {
        return;
    }
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        let reveal = server.cursor_reveal_authority();
        let desired = cursor.desired();
        let current = cursor.current();
        let presented_matches_current = presented_cursor.kms_equivalent_to(current);
        let capability_key_unchanged =
            cursor.capability_key_for(current) == cursor.capability_key_for(desired);
        format!(
            "event=cursor_plane_plan constraint={}/{} previous_delivery={:?} next_delivery={:?} delta_class={:?} cursor_action={:?} primary_action={:?} test_policy={:?} decision_reason={:?} desired_epoch={} cursor_revision={:?} desired_visible={} desired_position=({},{}) presented_delivery={:?} presented_visible={} presented_position=({},{}) presented_revision={:?} position_only_guard={} atomic_commit_pending={} attachable_primary={} presented_matches_current={} capability_key_unchanged={}",
            reveal.map_or(0, |reveal| reveal.constraint.constraint_id),
            reveal.map_or(0, |reveal| reveal.constraint.generation),
            presented_cursor.delivery,
            plan.decision.delivery,
            plan.delta_class,
            plan.decision.cursor_action,
            plan.decision.primary_action,
            plan.decision.test_policy,
            plan.decision.reason,
            cursor.desired_epoch(),
            cursor.desired_revision(),
            desired.visible,
            desired.x,
            desired.y,
            presented_cursor.delivery,
            presented_cursor.visible,
            presented_cursor.output_position.x,
            presented_cursor.output_position.y,
            presented_cursor.revision,
            plan.delta_class != CursorDeltaClass::PositionOnly || presented_matches_current,
            atomic_commit_pending,
            plan.attachable_primary
                .map_or(0, |primary| primary.transaction_id.get()),
            presented_matches_current,
            capability_key_unchanged,
        )
    });
}

pub(super) fn plan_primary_cursor_presentation(
    plan: Option<&RuntimePlanePlan>,
) -> KmsPrimaryCursorPresentation {
    plan.map_or(KmsPrimaryCursorPresentation::Preserve, |plan| {
        plan.primary_cursor_presentation
    })
}

pub(super) fn frozen_cursor_plan_for_render(
    delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    primary: KmsPrimaryCursorPresentation,
    plan: Option<&RuntimePlanePlan>,
) -> crate::native_output::presentation::plane::FrozenPrimaryCursorPlan {
    crate::native_output::presentation::plane::FrozenPrimaryCursorPlan {
        delivery,
        primary_presentation: match primary {
            KmsPrimaryCursorPresentation::Preserve => {
                crate::native_output::presentation::plane::FrozenPrimaryCursorPresentation::Preserve
            }
            KmsPrimaryCursorPresentation::Promote(state) => {
                crate::native_output::presentation::plane::FrozenPrimaryCursorPresentation::Promote(
                    state,
                )
            }
        },
        cursor_test_policy: match plan
            .map(|plan| plan.decision.test_policy)
            .unwrap_or(KmsCursorTestPolicy::NotApplicable)
        {
            KmsCursorTestPolicy::Required => {
                crate::native_output::presentation::plane::FrozenCursorTestPolicy::Required
            }
            KmsCursorTestPolicy::NotApplicable | KmsCursorTestPolicy::SkipProven => {
                crate::native_output::presentation::plane::FrozenCursorTestPolicy::Skip
            }
        },
    }
}

pub(super) fn freeze_cursor_plane_owner(
    assignment: Option<&CursorPlaneAssignment>,
    cursor: Option<&NativeAtomicCursor>,
) -> NativeResult<Option<FrozenCursorPlaneOwner>> {
    let assignment = assignment.unwrap_or(&CursorPlaneAssignment::Unchanged);
    let needs_owner = !matches!(assignment, CursorPlaneAssignment::Unchanged);
    if !needs_owner {
        return Ok(None);
    }
    let cursor = cursor.ok_or_else(|| io::Error::other("cursor assignment has no cursor state"))?;
    let state = match assignment {
        CursorPlaneAssignment::Atomic { state, .. } => state.as_ref(),
        CursorPlaneAssignment::Disabled | CursorPlaneAssignment::Unchanged => None,
    };
    let pin = state
        .filter(|state| state.framebuffer_id.is_some())
        .map(|state| cursor.pin_framebuffer_for(state))
        .transpose()?;
    Ok(Some(FrozenCursorPlaneOwner {
        revision: cursor.desired_revision(),
        client_source_key: cursor.client_source_key(),
        capability_key: state.and_then(|state| cursor.capability_key_for(state)),
        pin,
    }))
}

pub(super) fn trace_cursor_desired_state(
    server: &OwnCompositorServer,
    cursor: &NativeAtomicCursor,
) {
    if server.cursor_reveal_authority().is_none() {
        return;
    }
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        let reveal = server.cursor_reveal_authority();
        let desired = cursor.desired();
        let queued = cursor.worker_queued_submission();
        let revision = cursor.desired_revision();
        format!(
            "event=cursor_desired constraint={}/{} desired_epoch={} submitted_epoch={} revision_image={} revision_motion={} revision_visibility={} submitted_revision={:?} presented_revision={:?} source={} desired_visible={} desired_position=({},{}) hotspot=({},{}) size={}x{} framebuffer_id={:?} image_generation={} submitted={:?} current={:?} worker_queued_epoch={:?} worker_queued_revision={:?} worker_queued_state={:?} pending_token={:?} pending_is_primary={}",
            reveal.map_or(0, |reveal| reveal.constraint.constraint_id),
            reveal.map_or(0, |reveal| reveal.constraint.generation),
            cursor.desired_epoch(),
            cursor.submitted_epoch(),
            revision.image.get(),
            revision.motion.get(),
            revision.visibility.get(),
            cursor.submitted_revision(),
            cursor.presented_revision(),
            if cursor.client_source_key().is_some() {
                "client"
            } else {
                "theme"
            },
            desired.visible,
            desired.x,
            desired.y,
            desired.hotspot_x,
            desired.hotspot_y,
            desired.width,
            desired.height,
            desired.framebuffer_id,
            desired.image_generation,
            cursor.submitted_state(),
            cursor.current(),
            queued.map(|queued| queued.cursor_epoch),
            queued.map(|queued| queued.revision),
            queued.map(|queued| &queued.visual_state),
            cursor.pending_token(),
            cursor.pending_is_primary()
        )
    });
}

pub(super) fn freeze_cursor_assignment_for_render(
    effective_cursor: Option<&AtomicCursorVisualState>,
    cursor_epoch: u64,
    cursor: Option<&NativeAtomicCursor>,
) -> NativeResult<(
    Option<CursorPlaneAssignment>,
    Option<FrozenCursorPlaneOwner>,
)> {
    let assignment = effective_cursor.map(|state| CursorPlaneAssignment::Atomic {
        desired_epoch: cursor_epoch,
        state: Some(state.clone()),
    });
    let owner = freeze_cursor_plane_owner(assignment.as_ref(), cursor)?;
    Ok((assignment, owner))
}

/// Omit only a redundant, already presented theme cursor. Motion/image/
/// visibility revisions must agree even if the DRM payload happens to match.
fn confirmed_theme_cursor_unchanged(
    presented: PresentedCursorState,
    current: &AtomicCursorVisualState,
    desired: &AtomicCursorVisualState,
    revision: CursorRevision,
) -> bool {
    use crate::native_output::presentation::plane::CursorCoupling;
    presented.delivery == PresentedCursorDelivery::Hardware
        // Coupling names the last physical carrier, not whether hardware
        // pixels were baked into the primary. The native cursor supplies
        // authoritative source identity; older hardware promotions omit it.
        && matches!(presented.coupling, CursorCoupling::IndependentPlane | CursorCoupling::EmbeddedInPrimary)
        && matches!(presented.source, None | Some(CursorSource::Theme))
        && presented.visible && desired.visible && desired.framebuffer_id.is_some()
        && presented.revision == revision
        && presented.image_generation == Some(desired.image_generation)
        && presented.kms_equivalent_to(current)
        && current == desired
}

/// Keep the normal explicit assignment unless the optional protected-render
/// path proves that retaining the current hardware plane is sufficient.
pub(super) fn freeze_cursor_assignment_for_protected_render(
    effective_cursor: Option<&AtomicCursorVisualState>,
    cursor_epoch: u64,
    cursor: Option<&NativeAtomicCursor>,
    presented: PresentedCursorState,
    plan: Option<&RuntimePlanePlan>,
    allow_preserve: bool,
) -> NativeResult<(Option<CursorPlaneAssignment>, Option<FrozenCursorPlaneOwner>)> {
    use crate::native_output::presentation::plane_policy::{CursorGeometryClass, CursorPlaneAction, KmsCursorTestPolicy};
    if allow_preserve
        && let (Some(cursor), Some(effective), Some(plan)) = (cursor, effective_cursor, plan)
        && plan.decision.cursor_action == CursorPlaneAction::None
        && plan.decision.test_policy == KmsCursorTestPolicy::SkipProven
        && plan.primary_cursor_presentation == KmsPrimaryCursorPresentation::Preserve
        && cursor.client_source_key().is_none()
        && cursor.pending_token().is_none()
        && cursor.worker_queued_submission().is_none()
        && cursor.desired_epoch() == cursor_epoch
        && cursor.submitted_epoch() == cursor_epoch
        && cursor.presented_revision() == cursor.desired_revision()
        && cursor.desired() == effective
        && cursor.current_capability_proven()
        && cursor.capability_key_for(effective).is_some_and(|key| key.geometry_class == CursorGeometryClass::FullyVisible)
        && confirmed_theme_cursor_unchanged(presented, cursor.current(), effective, cursor.desired_revision())
    {
        return Ok((None, None));
    }
    freeze_cursor_assignment_for_render(effective_cursor, cursor_epoch, cursor)
}

#[test]
fn protected_render_preserves_only_exact_confirmed_theme_cursor() {
    use crate::native_output::presentation::plane::CursorCoupling;
    let mut current = AtomicCursorVisualState::hidden(64, 64);
    current.visible = true;
    current.framebuffer_id = Some(91);
    current.x = 100;
    current.y = 100;
    let revision = CursorRevision::initial();
    let mut presented = PresentedCursorState::from_atomic(revision, CursorCoupling::IndependentPlane, &current);
    presented.source = Some(CursorSource::Theme);
    assert!(confirmed_theme_cursor_unchanged(presented, &current, &current, revision));
    let mut changed = current;
    changed.x += 1;
    assert!(!confirmed_theme_cursor_unchanged(presented, &current, &changed, revision));
    changed = current;
    changed.image_generation += 1;
    assert!(!confirmed_theme_cursor_unchanged(presented, &current, &changed, revision));
    changed = current;
    changed.visible = false;
    assert!(!confirmed_theme_cursor_unchanged(presented, &current, &changed, revision));
    assert!(!confirmed_theme_cursor_unchanged(presented, &current, &current, revision.advance_motion()));
    let mut client = presented;
    client.source = Some(CursorSource::Client);
    assert!(!confirmed_theme_cursor_unchanged(client, &current, &current, revision));
    let mut embedded = presented;
    embedded.coupling = CursorCoupling::EmbeddedInPrimary;
    assert!(confirmed_theme_cursor_unchanged(embedded, &current, &current, revision));
    embedded.source = None; // physical worker promotion does not retain source
    assert!(confirmed_theme_cursor_unchanged(embedded, &current, &current, revision));
    embedded.delivery = PresentedCursorDelivery::Software;
    assert!(!confirmed_theme_cursor_unchanged(embedded, &current, &current, revision));
}

pub(super) fn trace_cursor_freeze(
    server: &OwnCompositorServer,
    cursor: Option<&NativeAtomicCursor>,
    assignment: Option<&CursorPlaneAssignment>,
    owner: Option<&FrozenCursorPlaneOwner>,
) {
    if server.cursor_reveal_authority().is_none() {
        return;
    }
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        let reveal = server.cursor_reveal_authority();
        format!(
            "event=cursor_freeze constraint={}/{} output_transaction_id=none pageflip_token=none desired_epoch={} frozen_revision={:?} cursor_assignment={:?} cursor_state={:?} client_source_key={:?} capability_key={:?} framebuffer_pin={:?}",
            reveal.map_or(0, |reveal| reveal.constraint.constraint_id),
            reveal.map_or(0, |reveal| reveal.constraint.generation),
            cursor.map_or(0, NativeAtomicCursor::desired_epoch),
            owner.map(|owner| owner.revision),
            assignment,
            assignment.and_then(|assignment| match assignment {
                CursorPlaneAssignment::Atomic { state, .. } => state.as_ref(),
                CursorPlaneAssignment::Disabled | CursorPlaneAssignment::Unchanged => None,
            }),
            owner.and_then(|owner| owner.client_source_key),
            owner.and_then(|owner| owner.capability_key),
            owner
                .and_then(|owner| owner.pin.as_ref())
                .map(|pin| pin.framebuffer_id().get())
        )
    });
}

pub(super) fn trace_presented_cursor(
    server: &mut OwnCompositorServer,
    ledger: &mut Option<CursorRevealTraceLedger>,
    identity: crate::native_output::presentation::plane::PlanePageflipIdentity,
    previous: crate::native_output::presentation::plane::PresentedCursorState,
    cursor: crate::native_output::presentation::plane::PresentedCursorState,
) {
    if !crate::pointer_debug::cursor_presentation_trace_enabled() {
        return;
    }
    let trace_identity = CursorRevealPhysicalIdentity::from_pageflip(identity);
    let entry = ledger
        .as_mut()
        .and_then(|ledger| ledger.take(trace_identity));
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        let reveal = entry.map(|entry| entry.snapshot.authority);
        format!(
            "event=cursor_presented constraint={}/{} pageflip_token={} output_generation={} crtc_id={} revision={:?} delivery={:?} coupling={:?} visible={} position=({},{}) hotspot=({},{}) framebuffer_id={:?} image_generation={:?} source={:?} reveal_attribution={}",
            reveal.map_or_else(
                || "unknown".to_string(),
                |reveal| reveal.constraint.constraint_id.to_string()
            ),
            reveal.map_or_else(
                || "unknown".to_string(),
                |reveal| reveal.constraint.generation.to_string()
            ),
            identity.token.get(),
            identity.output_epoch.get(),
            identity.crtc_id,
            cursor.revision,
            cursor.delivery,
            cursor.coupling,
            cursor.visible,
            cursor.output_position.x,
            cursor.output_position.y,
            cursor.hotspot.x,
            cursor.hotspot.y,
            cursor.framebuffer_id,
            cursor.image_generation,
            cursor.source,
            entry.is_some()
        )
    });
    let newly_visible = previous.delivery
        == crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden
        && cursor.delivery
            != crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden;
    if !newly_visible {
        return;
    }
    let Some(entry) = entry else {
        return;
    };
    let first_visible = ledger
        .as_mut()
        .is_some_and(|ledger| ledger.mark_first_visible(entry.reveal));
    if !first_visible {
        return;
    }
    crate::pointer_debug::cursor_presentation_log_lazy(|| {
        let reveal = entry.snapshot.authority;
        let comparison = entry.snapshot.compare(cursor);
        let mut comparison_fields = String::new();
        trace_comparison_fields(&mut comparison_fields, comparison);
        format!(
            "event=first_visible_cursor_presentation constraint={}/{} pageflip_token={} delivery={:?} coupling={:?} visible={} position=({},{}) hotspot=({},{}) framebuffer_id={:?} image_generation={:?} source={:?} authoritative_position=({},{}) {}",
            reveal.constraint.constraint_id,
            reveal.constraint.generation,
            identity.token.get(),
            cursor.delivery,
            cursor.coupling,
            cursor.visible,
            cursor.output_position.x,
            cursor.output_position.y,
            cursor.hotspot.x,
            cursor.hotspot.y,
            cursor.framebuffer_id,
            cursor.image_generation,
            cursor.source,
            reveal.final_position.x,
            reveal.final_position.y,
            comparison_fields
        )
    });
    server.complete_cursor_reveal_trace_if(entry.snapshot.authority);
}

pub(super) fn frozen_revision(
    effective_cursor: Option<&AtomicCursorVisualState>,
    cursor: Option<&NativeAtomicCursor>,
) -> Option<CursorRevision> {
    effective_cursor
        .and(cursor)
        .map(NativeAtomicCursor::desired_revision)
}

pub(super) fn freeze_primary_cursor_presentation(
    previous_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    next_delivery: crate::native_output::presentation::plane::PresentedCursorDelivery,
    effective_cursor: Option<&AtomicCursorVisualState>,
    atomic_cursor: Option<&NativeAtomicCursor>,
    cursor_epoch: u64,
    software_source: Option<CursorSource>,
) -> KmsPrimaryCursorPresentation {
    let needs_promotion = next_delivery
        == crate::native_output::presentation::plane::PresentedCursorDelivery::Software
        || (previous_delivery
            == crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            && next_delivery
                == crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden);
    if !needs_promotion {
        return KmsPrimaryCursorPresentation::Preserve;
    }
    let mut state = effective_cursor
        .cloned()
        .or_else(|| atomic_cursor.map(NativeAtomicCursor::desired).cloned())
        .unwrap_or_else(|| AtomicCursorVisualState::hidden(1, 1));
    state.visible = false;
    state.framebuffer_id = None;
    let revision = atomic_cursor.map_or_else(
        || {
            CursorRevision::from_legacy_epoch(
                std::num::NonZeroU64::new(cursor_epoch.max(1)).expect("cursor epoch is nonzero"),
            )
        },
        NativeAtomicCursor::desired_revision,
    );
    let mut presented =
        crate::native_output::presentation::plane::PresentedCursorState::from_atomic_with_delivery(
            revision,
            crate::native_output::presentation::plane::CursorCoupling::EmbeddedInPrimary,
            next_delivery,
            &state,
        );
    presented.source = if next_delivery == PresentedCursorDelivery::Software {
        software_source
    } else {
        None
    };
    KmsPrimaryCursorPresentation::Promote(presented)
}

pub(super) fn presented_delivery_for_plan(
    plan: Option<&RuntimePlanePlan>,
    hardware_state: &Option<AtomicCursorVisualState>,
) -> crate::native_output::presentation::plane::PresentedCursorDelivery {
    plan.map_or_else(
        || {
            hardware_state.as_ref().map_or(
                crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden,
                |state| {
                    if state.visible {
                        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware
                    } else {
                        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden
                    }
                },
            )
        },
        |plan| match plan.decision.delivery {
            CursorDeliveryChoice::Hardware { .. } => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware
            }
            CursorDeliveryChoice::Software { .. } => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            }
            CursorDeliveryChoice::Rejected { .. } | CursorDeliveryChoice::Hidden { .. } => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden
            }
        },
    )
}

pub(super) fn planned_cursor_hardware_usable(
    plan: Option<&RuntimePlanePlan>,
    atomic_cursor: Option<&NativeAtomicCursor>,
    cursor_render_mode: NativeCursorRenderMode,
    cursor_visible: bool,
) -> bool {
    plan.map_or_else(
        || {
            atomic_cursor.is_some_and(|cursor| {
                effective_atomic_cursor_state(cursor, cursor_render_mode, cursor_visible)
                    .hardware_usable()
            })
        },
        |plan| {
            matches!(
                plan.decision.delivery,
                CursorDeliveryChoice::Hardware { .. }
            )
        },
    )
}

pub(super) const fn plan_uses_hardware_cursor(plan: &RuntimePlanePlan) -> bool {
    matches!(
        plan.decision.delivery,
        CursorDeliveryChoice::Hardware { .. }
    )
}

pub(super) fn planned_client_cursor_software_work(
    plan: Option<&RuntimePlanePlan>,
    client_cursor_hardware_usable: bool,
    last_damage: Option<&NativeClientCursorDamageState>,
    current_damage: Option<NativeClientCursorDamageState>,
    client_surface_content_active: bool,
) -> bool {
    plan.is_some_and(|plan| {
        plan.decision.pacing_constraint == CursorPacingConstraint::ReactiveDouble
    }) && !client_cursor_hardware_usable
        && client_cursor_damage_changed(last_damage, current_damage.as_ref())
        && (client_surface_content_active || last_damage.is_some())
}

fn client_cursor_damage_changed(
    previous: Option<&NativeClientCursorDamageState>,
    current: Option<&NativeClientCursorDamageState>,
) -> bool {
    match (previous, current) {
        (Some(previous), Some(current)) => !previous.same_visual_state(current),
        (None, None) => false,
        _ => true,
    }
}

pub(super) fn planned_hardware_cursor_work_pending(
    plan: Option<&RuntimePlanePlan>,
    cursor_state_changed: bool,
    atomic_cursor: Option<&NativeAtomicCursor>,
    cursor_render_mode: NativeCursorRenderMode,
) -> bool {
    cursor_state_changed
        && plan.is_none_or(|plan| plan.delta_class != CursorDeltaClass::DeliveryModeTransition)
        && atomic_cursor.is_some_and(|cursor| {
            cursor.current().visible || cursor_render_mode == NativeCursorRenderMode::Hardware
        })
}

pub(super) fn effective_cursor_for_plan(
    plan: Option<&RuntimePlanePlan>,
    atomic_cursor: Option<&NativeAtomicCursor>,
    cursor_render_mode: NativeCursorRenderMode,
    cursor_visible: bool,
) -> Option<AtomicCursorVisualState> {
    // None means UNCHANGED to the primary submission pipeline, not disabled.
    // A composited cursor (or hidden cursor) must explicitly detach the KMS
    // plane in the same transaction that displays/removes the software sprite.
    // This also fences against a previously queued hardware-only update.
    let cursor = atomic_cursor?;
    if let Some(plan) = plan {
        if let Some(state) = plan.desired_hardware_state.as_ref() {
            return Some(state.clone());
        }
    } else if let Some(state) = effective_atomic_cursor_state(
        cursor, cursor_render_mode, cursor_visible
    ).kms_state() {
        return Some(state.clone());
    }
    Some(disabled_hardware_cursor(cursor))
}

/// A real DRM plane detach, not an absent/unchanged assignment.
pub(super) fn disabled_hardware_cursor(cursor: &NativeAtomicCursor) -> AtomicCursorVisualState {
    AtomicCursorVisualState {
        visible: false,
        framebuffer_id: None,
        ..cursor.desired().clone()
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cursor_damage_states(
    client_cursor: Option<oblivion_one::compositor::ClientCursorRenderState<'_>>,
    output_width: u32,
    output_height: u32,
    cursor_render_mode: NativeCursorRenderMode,
    cursor_visible: bool,
    client_surface_content_active: bool,
    input_state: &NativeInputState,
    cursor_image: &oblivion_one::cursor_theme::CompositorCursorImage,
) -> (
    Option<NativeClientCursorDamageState>,
    Option<NativeDamageRect>,
) {
    let client_damage = client_cursor.map(|cursor| {
        NativeClientCursorDamageState::from_cursor(output_width, output_height, cursor)
    });
    let software_damage = (cursor_render_mode == NativeCursorRenderMode::Software
        && cursor_visible
        && !client_surface_content_active)
        .then(|| {
            native_theme_cursor_rect(
                output_width,
                output_height,
                input_state.cursor_position(),
                cursor_image,
            )
        })
        .flatten();
    (client_damage, software_damage)
}

pub(super) fn log_client_cursor_path_if_changed(
    output_id: OutputId,
    last_path: &mut Option<NativeClientCursorPath>,
    client_surface_content_active: bool,
    hardware_eligible: bool,
    direct_active: bool,
    client_cursor: Option<oblivion_one::compositor::ClientCursorRenderState<'_>>,
    perf: NativePerfLogger,
) {
    let path = resolve_client_cursor_path(client_surface_content_active, hardware_eligible);
    if *last_path != Some(path) {
        *last_path = Some(path);
        log_client_cursor_path(
            output_id,
            perf,
            path,
            hardware_eligible,
            direct_active,
            client_cursor,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_cursor_policy_with_runtime_inputs(
    context: CursorPolicyContext<'_>,
    worker: Option<&crate::native_output::kms_worker::KmsCommitWorkerHandle>,
    output_generation: u64,
    crtc_id: u32,
    scheduled_target: Option<oblivion_one::native::presentation_deadline::PresentationTarget>,
    presented_cursor: crate::native_output::presentation::plane::PresentedCursorState,
    atomic_commit_pending: bool,
    perf: NativePerfLogger,
) -> RuntimePlanePlan {
    let attachable_primary = scheduled_target.and_then(|scheduled_target| {
        worker.and_then(|worker| {
            worker.attachable_primary(output_generation, crtc_id, scheduled_target)
        })
    });
    let validation_base_unchanged =
        !atomic_commit_pending && presented_cursor.kms_equivalent_to(context.cursor.current());
    let previous_delivery = match presented_cursor.delivery {
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden => {
            CursorDeliveryMode::Hidden
        }
        crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware => {
            CursorDeliveryMode::Hardware
        }
        crate::native_output::presentation::plane::PresentedCursorDelivery::Software => {
            CursorDeliveryMode::Software
        }
    };
    let plan = apply_cursor_policy(
        context,
        attachable_primary,
        previous_delivery,
        validation_base_unchanged,
    );
    perf.log("native.cursor_plane_policy", || {
        vec![
            NativePerfField::str("reason", format!("{:?}", plan.decision.reason)),
            NativePerfField::str("delta_class", format!("{:?}", plan.delta_class)),
            NativePerfField::str("delivery", format!("{:?}", plan.decision.delivery)),
            NativePerfField::str(
                "cursor_action",
                format!("{:?}", plan.decision.cursor_action),
            ),
            NativePerfField::str(
                "primary_action",
                format!("{:?}", plan.decision.primary_action),
            ),
            NativePerfField::str("pacing", format!("{:?}", plan.decision.pacing_constraint)),
            NativePerfField::str("test_policy", format!("{:?}", plan.decision.test_policy)),
            NativePerfField::bool("direct_compatible", plan.decision.direct_scanout_compatible),
            NativePerfField::u64(
                "attachable_primary",
                plan.attachable_primary
                    .map_or(0, |primary| primary.transaction_id.get()),
            ),
        ]
    });
    plan
}

fn build_runtime_plane_plan(
    mut input: PlaneSchedulingInput<'_>,
    previous_delivery: CursorDeliveryMode,
    previous_state: Option<&AtomicCursorVisualState>,
    next_state: Option<&AtomicCursorVisualState>,
    client_surface_content_active: bool,
    attachable_primary: Option<AttachablePrimary>,
    capability_key_unchanged: bool,
) -> RuntimePlanePlan {
    let provisional = {
        input.delta_class = CursorDeltaClass::Visual;
        schedule_planes(input)
    };
    let next_delivery = match provisional.delivery {
        CursorDeliveryChoice::Hardware { .. } => CursorDeliveryMode::Hardware,
        CursorDeliveryChoice::Software { .. } => CursorDeliveryMode::Software,
        CursorDeliveryChoice::Hidden { .. } | CursorDeliveryChoice::Rejected { .. } => {
            CursorDeliveryMode::Hidden
        }
    };
    input.next_delivery = next_delivery;
    // A worker-queued primary keeps the Atomic lane pending, but it is still
    // mutable until the worker freezes it.  A cursor sidecar offered during
    // that window is validated against the primary's immutable base and will
    // be merged into the same bundle, so the pending bit alone must not turn
    // an x/y-only cursor move into a visual update.  Once the primary is past
    // the attachable phase, `validation_base_unchanged` remains authoritative.
    let validation_base_unchanged = input.validation_base_unchanged || attachable_primary.is_some();
    input.validation_base_unchanged = validation_base_unchanged;
    let mut delta_class = classify_cursor_delta(
        previous_delivery,
        next_delivery,
        previous_state,
        next_state,
        validation_base_unchanged,
    );
    if delta_class == CursorDeltaClass::PositionOnly && !capability_key_unchanged {
        delta_class = CursorDeltaClass::Visual;
    }
    input.delta_class = delta_class;
    let decision = schedule_planes(input);
    let render_mode = match decision.delivery {
        CursorDeliveryChoice::Hardware { .. } => NativeCursorRenderMode::Hardware,
        CursorDeliveryChoice::Software { .. } | CursorDeliveryChoice::Rejected { .. } => {
            if client_surface_content_active {
                NativeCursorRenderMode::SoftwareClient
            } else {
                NativeCursorRenderMode::Software
            }
        }
        CursorDeliveryChoice::Hidden { .. } => {
            if client_surface_content_active {
                NativeCursorRenderMode::SoftwareClient
            } else {
                NativeCursorRenderMode::Software
            }
        }
    };
    RuntimePlanePlan {
        desired_hardware_state: matches!(decision.delivery, CursorDeliveryChoice::Hardware { .. })
            .then(|| next_state.cloned())
            .flatten(),
        decision,
        delta_class,
        render_mode,
        attachable_primary,
        primary_cursor_presentation: KmsPrimaryCursorPresentation::Preserve,
    }
}

pub(super) fn apply_cursor_policy(
    context: CursorPolicyContext<'_>,
    attachable_primary: Option<AttachablePrimary>,
    previous_delivery: CursorDeliveryMode,
    validation_base_unchanged: bool,
) -> RuntimePlanePlan {
    let CursorPolicyContext {
        cursor,
        cursor_visible,
        cursor_image_ready,
        output_width,
        output_height,
        cursor_preference,
        cursor_scheduling_policy,
        presented_primary,
        predictive_triple_active,
        client_surface_content_active,
        cursor_render_mode,
        last_client_cursor_damage,
    } = context;
    let policy_preference = if cursor_scheduling_policy == NativeCursorSchedulingPolicy::Software {
        CursorPreference::Software
    } else {
        match cursor_preference {
            NativeCursorPreference::Auto => CursorPreference::Auto,
            NativeCursorPreference::Hardware => CursorPreference::Hardware,
            NativeCursorPreference::Software => CursorPreference::Software,
        }
    };
    let primary_mode = if presented_primary.is_some_and(|assignment| assignment.is_direct()) {
        PlanePrimaryMode::Direct
    } else {
        PlanePrimaryMode::Composed
    };
    let prospective = AtomicCursorVisualState {
        visible: cursor_visible && cursor_image_ready,
        ..cursor.desired().clone()
    };
    let capability_key = cursor_image_ready
        .then(|| cursor.capability_key_for(&prospective))
        .flatten();
    let previous_capability_key = cursor.capability_key_for(cursor.current());
    let input = PlaneSchedulingInput {
        revision: cursor.desired_revision(),
        preference: policy_preference,
        visible: cursor_visible,
        geometry: CursorGeometryInput {
            pointer_x: prospective.x,
            pointer_y: prospective.y,
            hotspot_x: prospective.hotspot_x,
            hotspot_y: prospective.hotspot_y,
            cursor_width: prospective.width,
            cursor_height: prospective.height,
            output_width,
            output_height,
        },
        geometry_valid: capability_key.is_some(),
        hardware: capability_key.map(|key| CursorHardwareCapability { key }),
        capabilities: cursor.capability_cache(),
        primary_mode,
        software_allowed: true,
        predictive_triple_active,
        cursor_kms_changed: !prospective.kms_equivalent(cursor.current()),
        hardware_plane_visible: cursor.current().visible,
        delta_class: CursorDeltaClass::Visual,
        previous_delivery,
        next_delivery: CursorDeliveryMode::Hidden,
        validation_base_unchanged,
        attachable_primary: attachable_primary.map(|primary| primary.transaction_id),
    };
    let mut plan = build_runtime_plane_plan(
        input,
        previous_delivery,
        Some(cursor.current()),
        Some(&prospective),
        client_surface_content_active,
        attachable_primary,
        previous_capability_key == capability_key,
    );
    plan.primary_cursor_presentation = freeze_primary_cursor_presentation(
        match previous_delivery {
            CursorDeliveryMode::Hidden => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden
            }
            CursorDeliveryMode::Hardware => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware
            }
            CursorDeliveryMode::Software => {
                crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            }
        },
        presented_delivery_for_plan(Some(&plan), &None),
        Some(&prospective),
        Some(cursor),
        cursor.desired_epoch(),
        Some(if client_surface_content_active { CursorSource::Client } else { CursorSource::Theme }),
    );
    cursor.set_scheduled_test_policy(plan.decision.test_policy);
    match plan.decision.delivery {
        CursorDeliveryChoice::Hardware { .. } => {
            cursor.set_visible(true);
            *cursor_render_mode = plan.render_mode;
        }
        CursorDeliveryChoice::Software { .. } => {
            cursor.set_visible(false);
            *cursor_render_mode = plan.render_mode;
            *last_client_cursor_damage = None;
            cursor.note_software_fallback();
        }
        CursorDeliveryChoice::Hidden { .. } | CursorDeliveryChoice::Rejected { .. } => {
            cursor.set_visible(false);
            *cursor_render_mode = plan.render_mode;
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::kms_worker::{
        AttachablePrimaryPhase, KmsCommitBundleIdentity, KmsValidationBase,
    };
    use crate::native_output::presentation::plane::{CursorRevision, PresentedPlaneSnapshot};
    use crate::native_output::presentation::plane_policy::{
        CursorCapabilityKey, CursorGeometryClass, PlaneCapabilityCache,
    };
    use oblivion_one::native::presentation_deadline::{
        MonotonicTimestampNs, PresentationTarget, PresentationTargetReason,
    };
    use std::time::Duration;

    fn key() -> CursorCapabilityKey {
        CursorCapabilityKey {
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            output_generation: 1,
            crtc_id: 7,
            plane_id: 8,
            mode_width: 1920,
            mode_height: 1080,
            output_transform: 0,
            output_scale_milli: 1_000,
            format: oblivion_one::native::kms::DRM_FORMAT_ARGB8888,
            modifier: 0,
            cursor_width: 64,
            cursor_height: 64,
            hotspot_property_available: false,
            geometry_class: CursorGeometryClass::FullyVisible,
            source_x: 0,
            source_y: 0,
            source_width: 64 << 16,
            source_height: 64 << 16,
            destination_x: 0,
            destination_y: 0,
            destination_width: 64,
            destination_height: 64,
        }
    }

    fn attachable_primary() -> AttachablePrimary {
        let transaction_id =
            OutputTransactionId::new(std::num::NonZeroU64::new(11).expect("test transaction ID"));
        let token = PageFlipToken::new(12).expect("test pageflip token");
        let target = PresentationTarget {
            sequence: 2,
            presentation_time: MonotonicTimestampNs::new(20),
            submit_not_before: MonotonicTimestampNs::new(10),
            render_start_deadline: MonotonicTimestampNs::new(9),
            refresh_interval: Duration::from_nanos(10),
            reason: PresentationTargetReason::PredictedPressure,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: oblivion_one::native::presentation_deadline::PrimaryRefreshClaim {
                sequence: 2,
                presentation_time: MonotonicTimestampNs::new(20),
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        };
        let identity = KmsCommitBundleIdentity {
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            id: crate::native_output::presentation::plane::KmsCommitBundleId::from_pageflip_token(
                token,
            ),
            token,
            output_generation: 1,
            crtc_id: 7,
            primary_transaction_id: Some(transaction_id),
            cursor_transaction_id: None,
            overlay_transaction_id: None,
        };
        AttachablePrimary {
            transaction_id,
            bundle_identity: identity,
            cursor_revision: None,
            validation_base: KmsValidationBase::Presented {
                output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
                snapshot: PresentedPlaneSnapshot::initial(PresentedCursorState::hidden()),
                output_generation: 1,
                crtc_id: 7,
            },
            output_generation: 1,
            crtc_id: 7,
            target,
            phase: AttachablePrimaryPhase::Queued,
        }
    }

    #[test]
    fn protected_render_freeze_uses_real_policy_and_retains_required_ownership() {
        let mut cursor = NativeAtomicCursor::test_confirmed_theme_for_worker();
        let mut presented = cursor.presented_plane_state();
        // Match the ordinary worker primary promotion, which does not set
        // source and records the hardware update's combined carrier.
        presented.source = None;
        presented.coupling = crate::native_output::presentation::plane::CursorCoupling::EmbeddedInPrimary;
        let state = *cursor.desired();
        let mut render_mode = NativeCursorRenderMode::Hardware;
        let mut damage = None;
        let plan = apply_cursor_policy(CursorPolicyContext {
            cursor: &mut cursor,
            cursor_visible: true,
            cursor_image_ready: true,
            output_width: 1920,
            output_height: 1080,
            cursor_preference: NativeCursorPreference::Auto,
            cursor_scheduling_policy: NativeCursorSchedulingPolicy::Auto,
            presented_primary: None,
            predictive_triple_active: false,
            client_surface_content_active: false,
            cursor_render_mode: &mut render_mode,
            last_client_cursor_damage: &mut damage,
        }, None, CursorDeliveryMode::Hardware, true);
        assert_eq!(plan.decision.cursor_action, CursorPlaneAction::None);
        assert_eq!(plan.decision.test_policy, KmsCursorTestPolicy::SkipProven);
        let (assignment, owner) = freeze_cursor_assignment_for_protected_render(
            Some(&state), cursor.desired_epoch(), Some(&cursor), presented, Some(&plan), true,
        ).unwrap();
        assert!(assignment.is_none() && owner.is_none());
        let (assignment, owner) = freeze_cursor_assignment_for_protected_render(
            Some(&state), cursor.desired_epoch(), Some(&cursor), presented, Some(&plan), false,
        ).unwrap();
        assert!(matches!(assignment, Some(CursorPlaneAssignment::Atomic { .. })));
        assert!(owner.is_some());
        cursor.set_position(101, 100);
        let (assignment, owner) = freeze_cursor_assignment_for_protected_render(
            Some(cursor.desired()), cursor.desired_epoch(), Some(&cursor), presented, Some(&plan), true,
        ).unwrap();
        assert!(matches!(assignment, Some(CursorPlaneAssignment::Atomic { .. })));
        assert!(owner.is_some(), "motion debt must retain the ordinary carrier");
    }

    #[test]
    fn software_and_hidden_cursor_submit_explicit_hardware_detach() {
        let cursor = crate::native_output::test_cursor_for_worker();
        for (mode, visible) in [
            (NativeCursorRenderMode::SoftwareClient, true),
            (NativeCursorRenderMode::Software, true),
            (NativeCursorRenderMode::Software, false),
        ] {
            let effective = effective_cursor_for_plan(None, Some(&cursor), mode, visible)
                .expect("an atomic cursor must explicitly detach its plane");
            assert!(!effective.visible);
            assert_eq!(effective.framebuffer_id, None);
            let (assignment, owner) = freeze_cursor_assignment_for_render(
                Some(&effective), cursor.desired_epoch(), Some(&cursor),
            ).unwrap();
            assert!(matches!(assignment, Some(CursorPlaneAssignment::Atomic {
                state: Some(state), ..
            }) if !state.visible && state.framebuffer_id.is_none()));
            assert!(owner.is_some());
        }
        assert!(effective_cursor_for_plan(None, None, NativeCursorRenderMode::Software, true).is_none());
    }

    #[test]
    fn runtime_adapter_decision_is_the_pure_scheduler_decision() {
        let mut capabilities = PlaneCapabilityCache::default();
        let capability_key = key();
        capabilities.mark_proven(capability_key);
        let mut previous = AtomicCursorVisualState::hidden(64, 64);
        previous.visible = true;
        previous.framebuffer_id = Some(9);
        let mut next = previous.clone();
        next.x = 12;
        let input = PlaneSchedulingInput {
            revision: CursorRevision::initial().advance_motion(),
            preference: CursorPreference::Auto,
            visible: true,
            geometry: CursorGeometryInput {
                pointer_x: next.x,
                pointer_y: next.y,
                hotspot_x: next.hotspot_x,
                hotspot_y: next.hotspot_y,
                cursor_width: next.width,
                cursor_height: next.height,
                output_width: 1920,
                output_height: 1080,
            },
            geometry_valid: true,
            hardware: Some(CursorHardwareCapability {
                key: capability_key,
            }),
            capabilities: &capabilities,
            primary_mode: PlanePrimaryMode::Direct,
            software_allowed: true,
            predictive_triple_active: true,
            cursor_kms_changed: true,
            hardware_plane_visible: true,
            delta_class: CursorDeltaClass::PositionOnly,
            previous_delivery: CursorDeliveryMode::Hardware,
            next_delivery: CursorDeliveryMode::Hardware,
            validation_base_unchanged: true,
            attachable_primary: None,
        };
        let expected = schedule_planes(input);
        let plan = build_runtime_plane_plan(
            input,
            CursorDeliveryMode::Hardware,
            Some(&previous),
            Some(&next),
            false,
            None,
            true,
        );
        assert_eq!(plan.decision, expected);
        assert_eq!(plan.delta_class, CursorDeltaClass::PositionOnly);
        assert_eq!(plan.decision.cursor_action, CursorPlaneAction::Independent);
        assert_eq!(plan.render_mode, NativeCursorRenderMode::Hardware);

        let crop_changed = build_runtime_plane_plan(
            input,
            CursorDeliveryMode::Hardware,
            Some(&previous),
            Some(&next),
            false,
            None,
            false,
        );
        assert_eq!(crop_changed.delta_class, CursorDeltaClass::Visual);
        assert_eq!(
            crop_changed.decision.test_policy,
            KmsCursorTestPolicy::Required
        );
    }

    #[test]
    fn attachable_worker_primary_keeps_position_only_cursor_motion_position_only() {
        let mut capabilities = PlaneCapabilityCache::default();
        let capability_key = key();
        capabilities.mark_proven(capability_key);
        let mut previous = AtomicCursorVisualState::hidden(64, 64);
        previous.visible = true;
        previous.framebuffer_id = Some(9);
        let mut next = previous.clone();
        next.x = 12;
        let input = PlaneSchedulingInput {
            revision: CursorRevision::initial().advance_motion(),
            preference: CursorPreference::Auto,
            visible: true,
            geometry: CursorGeometryInput {
                pointer_x: next.x,
                pointer_y: next.y,
                hotspot_x: next.hotspot_x,
                hotspot_y: next.hotspot_y,
                cursor_width: next.width,
                cursor_height: next.height,
                output_width: 1920,
                output_height: 1080,
            },
            geometry_valid: true,
            hardware: Some(CursorHardwareCapability {
                key: capability_key,
            }),
            capabilities: &capabilities,
            primary_mode: PlanePrimaryMode::Composed,
            software_allowed: true,
            predictive_triple_active: true,
            cursor_kms_changed: true,
            hardware_plane_visible: true,
            delta_class: CursorDeltaClass::Visual,
            previous_delivery: CursorDeliveryMode::Hardware,
            next_delivery: CursorDeliveryMode::Hardware,
            validation_base_unchanged: false,
            attachable_primary: Some(OutputTransactionId::new(
                std::num::NonZeroU64::new(11).expect("test transaction ID"),
            )),
        };

        let plan = build_runtime_plane_plan(
            input,
            CursorDeliveryMode::Hardware,
            Some(&previous),
            Some(&next),
            false,
            Some(attachable_primary()),
            true,
        );

        assert_eq!(plan.delta_class, CursorDeltaClass::PositionOnly);
        assert_eq!(plan.decision.cursor_action, CursorPlaneAction::Independent);
        assert_eq!(plan.decision.test_policy, KmsCursorTestPolicy::SkipProven);
    }
}
