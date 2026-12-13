use super::direct_plan::{
    PreparedPrimaryArbitration, PreparedPrimaryArbitrationInput, arbitrate_prepared_primary,
};
use super::planner::NativePresentationPath;
use super::*;
use oblivion_one::native::kms::KmsBackendKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectPrimaryPendingPhase {
    WorkerQueued,
    KernelSubmitted,
}

impl DirectPrimaryPendingPhase {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::WorkerQueued => "worker_queued",
            Self::KernelSubmitted => "kernel_submitted",
        }
    }
}

pub(super) fn direct_primary_in_flight_phase(
    arbiter: &AtomicCommitArbiter,
) -> Option<DirectPrimaryPendingPhase> {
    if matches!(
        arbiter.worker_queued_kind(),
        Some(AtomicCommitKind::DirectPrimary { .. })
    ) {
        Some(DirectPrimaryPendingPhase::WorkerQueued)
    } else if matches!(
        arbiter.kernel_submitted_kind(),
        Some(AtomicCommitKind::DirectPrimary { .. })
    ) {
        Some(DirectPrimaryPendingPhase::KernelSubmitted)
    } else {
        None
    }
}

pub(super) fn suppress_composited_render_while_direct_pending(
    arbiter: &AtomicCommitArbiter,
    scheduler_decision: &mut SchedulerDecision,
    queued_redraw_requested: &mut bool,
) -> Option<(DirectPrimaryPendingPhase, SchedulerDecision)> {
    let phase = direct_primary_in_flight_phase(arbiter)?;
    if !matches!(
        *scheduler_decision,
        SchedulerDecision::Render | SchedulerDecision::RenderAhead
    ) {
        return None;
    }

    let suppressed_decision = *scheduler_decision;
    *scheduler_decision = SchedulerDecision::WaitForPageFlip;
    *queued_redraw_requested = true;
    Some((phase, suppressed_decision))
}

fn should_inspect_direct_scanout(
    preference: NativeDirectScanoutPreference,
    direct_active: bool,
) -> bool {
    preference.enabled() || direct_active
}

pub(super) struct DirectPresentationInspection {
    pub(super) cursor_direct_compatible: bool,
    pub(super) atomic_primary_commit_pending: bool,
    pub(super) direct_candidate_changed: bool,
    pub(super) direct_candidate_eligible: bool,
    pub(super) primary_visual_work_pending: bool,
    pub(super) composition_required: bool,
    pub(super) candidate_key: Option<DirectScanoutCandidateKey>,
    pub(super) inspected_candidate: Option<oblivion_one::compositor::DirectScanoutSceneCandidate>,
    pub(super) inspected_render_generation: u64,
    pub(super) candidate_surface_id: Option<u32>,
    pub(super) feedback_retention_surface_id: Option<u32>,
    pub(super) scene_blocker: Option<&'static str>,
    pub(super) scaled_probe_candidate:
        Option<oblivion_one::compositor::DirectScanoutProbeCandidate>,
    pub(super) buffer_size_mismatch_rejection: bool,
}

pub(super) struct DirectPresentationInputs<'a> {
    pub(super) server: &'a OwnCompositorServer,
    pub(super) output_id: OutputId,
    pub(super) kms_kind: KmsBackendKind,
    pub(super) atomic_cursor: Option<&'a NativeAtomicCursor>,
    pub(super) cursor_render_mode: NativeCursorRenderMode,
    pub(super) cursor_visible: bool,
    pub(super) client_surface_content_active: bool,
    pub(super) client_cursor_hardware_usable: bool,
    pub(super) legacy_cursor_available: bool,
    pub(super) page_flip_pending: bool,
    pub(super) atomic_commit_pending: bool,
    pub(super) output_epoch: crate::native_output::OutputEpochId,
    pub(super) effective_cursor: Option<&'a AtomicCursorVisualState>,
    pub(super) last_direct_candidate_key: &'a mut Option<DirectScanoutCandidateKey>,
    pub(super) scene_changed: bool,
    pub(super) pending_frame_work: bool,
    pub(super) pending_interactive_visual_work: bool,
    pub(super) primary_redraw_requested: bool,
    pub(super) composited_capture_pending: bool,
    pub(super) direct_active: bool,
    pub(super) direct_scanout_preference: NativeDirectScanoutPreference,
    pub(super) plane_decision: Option<&'a PlaneSchedulingDecision>,
}

pub(super) const fn interactive_visual_render_admission_allowed(
    scheduler_decision: SchedulerDecision,
    presentation_path: NativePresentationPath,
) -> bool {
    matches!(
        scheduler_decision,
        SchedulerDecision::Render | SchedulerDecision::RenderAhead
    ) && matches!(
        presentation_path,
        NativePresentationPath::CompositedPrimary | NativePresentationPath::IdleComposited
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompositedPrimaryAdmission {
    NoPrimaryWork,
    Render,
}

pub(super) const fn composited_primary_admission(
    output_damage_empty: bool,
    effective_redraw_requested: bool,
    effect_continuous_visible: bool,
    interactive_visual_applied: bool,
    physical_state_may_change: bool,
) -> CompositedPrimaryAdmission {
    if output_damage_empty
        && !effective_redraw_requested
        && !effect_continuous_visible
        && !interactive_visual_applied
        && !physical_state_may_change
    {
        CompositedPrimaryAdmission::NoPrimaryWork
    } else {
        CompositedPrimaryAdmission::Render
    }
}

/// A recovery commit must reach the display even when the logical scene is
/// unchanged. Repaint the complete primary; do not rely on retained damage
/// from the rejected assignment.
pub(super) fn direct_recovery_damage(
    recovery_pending: bool,
    damage: crate::native_output::NativeOutputDamage,
    width: u32,
    height: u32,
) -> crate::native_output::NativeOutputDamage {
    if recovery_pending {
        crate::native_output::NativeOutputDamage::full_output(width, height)
    } else {
        damage
    }
}

fn direct_candidate_changed(
    direct_candidate_key: Option<DirectScanoutCandidateKey>,
    last_direct_candidate_key: Option<DirectScanoutCandidateKey>,
    scene_changed: bool,
    direct_active: bool,
    pending_frame_work: bool,
) -> bool {
    direct_candidate_key != last_direct_candidate_key
        || direct_candidate_key.is_some()
            // Merely observing a candidate while the primary lane is busy
            // must not consume its visual demand. A queued redraw is commonly
            // the reason we are here again after that pageflip.
            && (scene_changed || (direct_active && pending_frame_work))
}

pub(super) fn inspect_direct_presentation(
    inputs: DirectPresentationInputs<'_>,
    scaled_probe_enabled: bool,
) -> DirectPresentationInspection {
    let cursor_direct_compatible = if inputs.kms_kind == KmsBackendKind::Atomic {
        if let Some(decision) = inputs.plane_decision {
            decision.direct_scanout_compatible
        } else {
            if inputs.client_surface_content_active {
                !inputs.cursor_visible || inputs.client_cursor_hardware_usable
            } else {
                inputs.atomic_cursor.as_ref().is_some_and(|cursor| {
                    atomic_cursor_visibility_policy(
                        cursor.desired().visible,
                        cursor.capability_quarantined(),
                        inputs.cursor_render_mode,
                        inputs.cursor_visible,
                    )
                    .direct_compatible(inputs.cursor_visible)
                }) || !inputs.cursor_visible
            }
        }
    } else {
        true
    };
    let atomic_primary_commit_pending = inputs.page_flip_pending || inputs.atomic_commit_pending;
    let inspect_candidate =
        should_inspect_direct_scanout(inputs.direct_scanout_preference, inputs.direct_active);
    let mut scene_analysis = (scaled_probe_enabled || inspect_candidate).then(|| {
        inputs
            .server
            .direct_scanout_scene_decision(scaled_probe_enabled)
    });
    // Allocation preferences must survive ordinary pending commits. Actual
    // presentation below still requires the fully validated direct candidate.
    let candidate_surface_id = scene_analysis
        .as_ref()
        .filter(|_| inputs.direct_scanout_preference.enabled())
        .and_then(|analysis| analysis.feedback_surface_id());
    let feedback_retention_surface_id = scene_analysis
        .as_ref()
        .filter(|_| inputs.direct_scanout_preference.enabled())
        .and_then(|analysis| analysis.feedback_retention_surface_id());
    let scene_blocker = scene_analysis
        .as_ref()
        .and_then(|analysis| analysis.blockers.primary())
        .map(|reason| reason.as_str());
    // The analysis owns its DMA-BUF handles. Transfer them instead of
    // cloning the plane vector and every FD reference on every inspection.
    let direct_candidate = inspect_candidate
        .then(|| {
            scene_analysis
                .as_mut()
                .and_then(|analysis| analysis.candidate.take())
        })
        .flatten();
    let scaled_probe_candidate = scaled_probe_enabled
        .then(|| {
            scene_analysis
                .as_mut()
                .and_then(|analysis| analysis.probe_candidate.take())
        })
        .flatten();
    let buffer_size_mismatch_rejection = scaled_probe_enabled
        && scene_analysis.as_ref().is_some_and(|analysis| {
            analysis.blockers.reasons()
                == [oblivion_one::compositor::DirectScanoutSceneRejection::BufferSizeMismatch]
        });
    let direct_candidate_eligible = inputs.direct_scanout_preference.enabled()
        && direct_candidate.is_some()
        && !inputs.composited_capture_pending
        && !inputs.pending_interactive_visual_work;
    let direct_candidate_key = direct_candidate
        .as_ref()
        .and_then(|candidate| {
            (!inputs.pending_interactive_visual_work && !inputs.composited_capture_pending).then(|| {
                DirectScanoutCandidateKey::from_candidate(
                    candidate,
                    inputs.output_id,
                    inputs.output_epoch.get(),
                    super::scanout::direct_cursor_content_key(
                        inputs.effective_cursor,
                        cursor_direct_compatible,
                    ),
                    0,
                )
            })
        })
        .flatten();
    let direct_candidate_changed = inspect_candidate
        && direct_candidate_changed(
            direct_candidate_key,
            *inputs.last_direct_candidate_key,
            inputs.scene_changed,
            inputs.direct_active,
            inputs.pending_frame_work,
        );
    *inputs.last_direct_candidate_key = direct_candidate_key;
    let primary_visual_work_pending =
        inputs.scene_changed || inputs.pending_frame_work || inputs.primary_redraw_requested
            || inputs.composited_capture_pending;
    let composition_required = (inputs.client_surface_content_active
        && !inputs.client_cursor_hardware_usable)
        || (inputs.cursor_render_mode.is_software() && inputs.cursor_visible)
        || (inputs.cursor_visible
            && inputs.cursor_render_mode == NativeCursorRenderMode::Hardware
            && inputs.atomic_cursor.is_none()
            && !inputs.legacy_cursor_available)
        || inputs.plane_decision.is_some_and(|decision| {
            matches!(
                decision.primary_action,
                PrimaryPlaneAction::TransitionToComposed | PrimaryPlaneAction::RequirePrimaryFrame
            )
        })
        || !cursor_direct_compatible
        || inputs.composited_capture_pending
        || inputs.pending_interactive_visual_work
        || !inputs.direct_scanout_preference.enabled()
        || (inputs.direct_active && !direct_candidate_eligible);
    DirectPresentationInspection {
        cursor_direct_compatible,
        atomic_primary_commit_pending,
        direct_candidate_changed,
        direct_candidate_eligible,
        primary_visual_work_pending,
        composition_required,
        candidate_key: direct_candidate_key,
        inspected_candidate: direct_candidate,
        inspected_render_generation: inputs.server.render_generation(),
        candidate_surface_id,
        feedback_retention_surface_id,
        scene_blocker,
        scaled_probe_candidate,
        buffer_size_mismatch_rejection,
    }
}

pub(super) fn suppress_direct_render_ahead(
    presentation_path: NativePresentationPath,
    scheduler_decision: &mut SchedulerDecision,
    scanout: &mut NativeScanoutBackend,
    perf: NativePerfLogger,
) {
    if presentation_path == NativePresentationPath::DirectPrimary
        && *scheduler_decision == SchedulerDecision::RenderAhead
    {
        *scheduler_decision = SchedulerDecision::Render;
        scanout.note_direct_composited_render_ahead_suppressed();
        perf.log("direct_scanout", || {
            vec![NativePerfField::str(
                "event",
                "suppressed_composited_render_ahead",
            )]
        });
    }
    if presentation_path == NativePresentationPath::IdleDirect
        && matches!(
            *scheduler_decision,
            SchedulerDecision::Render | SchedulerDecision::RenderAhead
        )
    {
        *scheduler_decision = SchedulerDecision::WaitForPageFlip;
        scanout.note_direct_composited_render_ahead_suppressed();
        perf.log("direct_scanout", || {
            vec![NativePerfField::str(
                "event",
                "suppressed_composited_render_ahead",
            )]
        });
    }
}

pub(super) fn log_prepared_primary_arbitration(
    perf: NativePerfLogger,
    pipeline: Option<&OutputPipelineSnapshot>,
    output_transactions: &OutputTransactionLedger,
    direct_key: DirectScanoutCandidateKey,
    cursor_compatible: bool,
    composition_blocked: bool,
) {
    let Some(PreparedCompositedState::Ready { transaction_id, .. }) =
        pipeline.map(|snapshot| snapshot.prepared)
    else {
        return;
    };
    let Some(transaction) = output_transactions.transaction(transaction_id) else {
        return;
    };
    let arbitration = arbitrate_prepared_primary(PreparedPrimaryArbitrationInput {
        composed: transaction_id,
        state: transaction.state(),
        output_generation: transaction.descriptor().output_generation(),
        equivalent_direct_key: transaction.descriptor().equivalent_direct_key(),
        direct_key,
        cursor_compatible,
        composition_blocked,
        // Protocol obligations are never transferred implicitly. The ready
        // frame remains authoritative until an explicit transfer primitive
        // can atomically move its batch to the direct transaction.
        obligations_transferable: false,
    });
    debug_assert!(!matches!(
        arbitration,
        PreparedPrimaryArbitration::SupersedeWithEquivalentDirect { .. }
    ));
    perf.log("direct_scanout", || {
        vec![
            NativePerfField::str("event", "prepared_primary_arbitration"),
            NativePerfField::str("result", format!("{arbitration:?}")),
            NativePerfField::u64("transaction_id", transaction_id.get()),
            NativePerfField::u64("content_epoch", direct_key.content.content_epoch.get()),
        ]
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::presentation::transaction::{
        DirectPresentationStateDisposition, OutputPresentationStateKey,
        classify_direct_presentation_state, kms_presentation_state_is_represented,
    };
    use std::num::NonZeroU64;

    fn candidate_key() -> DirectScanoutCandidateKey {
        DirectScanoutCandidateKey {
            primary_geometry: None,
            output_id: oblivion_one::core::OutputId::from_raw(1).expect("nonzero output id"),
            content: OutputContentKey::new(
                7,
                NonZeroU64::new(1).expect("buffer id"),
                ContentEpochId::new(NonZeroU64::new(1).expect("content epoch")),
                1920,
                1080,
                0x3432_5241,
                0,
                0,
                1_000,
                0,
            ),
            output_generation: 1,
            cursor_content_key: None,
            color_epoch: 0,
        }
    }

    #[test]
    fn observed_candidate_does_not_consume_unpresented_scene_demand() {
        let key = candidate_key();
        // Observed while a composed primary is pending, then reconsidered
        // after its pageflip with the same key and still-unrendered scene.
        assert!(direct_candidate_changed(
            Some(key),
            None,
            true,
            false,
            false
        ));
        assert!(direct_candidate_changed(
            Some(key),
            Some(key),
            true,
            false,
            false
        ));
        assert!(direct_candidate_changed(
            Some(key),
            Some(key),
            true,
            true,
            false
        ));
        // No scene change or protocol work: don't create an idle redraw loop.
        assert!(!direct_candidate_changed(
            Some(key),
            Some(key),
            false,
            false,
            false
        ));
        assert!(!direct_candidate_changed(
            Some(key),
            Some(key),
            false,
            true,
            false
        ));
        // Candidate loss remains a distinct transition for composition fallback.
        assert!(direct_candidate_changed(
            None,
            Some(key),
            false,
            true,
            false
        ));
    }

    #[test]
    fn static_direct_capture_requires_composition_and_rechecks_candidate_afterwards() {
        use super::super::planner::{NativePresentationPlanInput, plan_native_presentation_path};
        let key = candidate_key();
        let capture = NativePresentationPlanInput {
            direct_active: true,
            direct_candidate_changed: direct_candidate_changed(None, Some(key), false, true, false),
            direct_candidate_eligible: false,
            primary_visual_work_pending: true,
            composition_required: true,
            cursor_changed: false,
            cursor_hardware_usable: true,
            cursor_visible: false,
            atomic_commit_pending: false,
            plane_delta_allowed: false,
            render_ahead_requested: false,
        };
        assert_eq!(plan_native_presentation_path(capture), NativePresentationPath::CompositedPrimary);
        assert_eq!(plan_native_presentation_path(NativePresentationPlanInput {
            atomic_commit_pending: true, ..capture
        }), NativePresentationPath::IdleDirect);
        assert_eq!(plan_native_presentation_path(NativePresentationPlanInput {
            direct_active: false,
            direct_candidate_changed: direct_candidate_changed(Some(key), None, false, false, false),
            direct_candidate_eligible: true,
            primary_visual_work_pending: false,
            composition_required: false,
            ..capture
        }), NativePresentationPath::DirectPrimary);
    }

    #[test]
    fn pending_protocol_work_reenters_an_active_direct_assignment() {
        let key = candidate_key();

        let reconsidered = direct_candidate_changed(Some(key), Some(key), false, true, true);
        assert!(reconsidered);
        assert!(!direct_candidate_changed(
            Some(key),
            Some(key),
            false,
            false,
            true,
        ));

        let confirmed = OutputPresentationStateKey {
            mode: oblivion_one::compositor::OutputPresentationMode::Vsync,
            content_type: oblivion_one::compositor::DrmContentType::Graphics,
            output_generation: 1,
        };
        let requested = OutputPresentationStateKey {
            mode: oblivion_one::compositor::OutputPresentationMode::AdaptiveSync,
            ..confirmed
        };
        assert_eq!(
            classify_direct_presentation_state(requested, confirmed, None),
            DirectPresentationStateDisposition::TransitionRequired
        );

        let path = super::super::planner::plan_native_presentation_path(
            super::super::planner::NativePresentationPlanInput {
                direct_active: true,
                direct_candidate_changed: reconsidered,
                direct_candidate_eligible: true,
                primary_visual_work_pending: true,
                composition_required: false,
                cursor_changed: false,
                cursor_hardware_usable: true,
                cursor_visible: false,
                atomic_commit_pending: false,
                plane_delta_allowed: false,
                render_ahead_requested: false,
            },
        );
        assert_eq!(path, NativePresentationPath::DirectPrimary);
    }

    #[test]
    fn direct_recovery_requires_physical_primary_even_for_unchanged_scene() {
        let normal = direct_recovery_damage(
            false,
            crate::native_output::NativeOutputDamage::empty(),
            1920,
            1080,
        );
        assert!(normal.is_empty());
        let recovery = direct_recovery_damage(
            true,
            crate::native_output::NativeOutputDamage::empty(),
            1920,
            1080,
        );
        assert_eq!(recovery.pixels, 1920 * 1080);
        assert_eq!(
            composited_primary_admission(recovery.is_empty(), false, false, false, false),
            CompositedPrimaryAdmission::Render
        );
    }

    #[test]
    fn empty_damage_admits_composited_state_transition_and_keeps_confirmed_noop() {
        let vsync = OutputPresentationStateKey {
            mode: oblivion_one::compositor::OutputPresentationMode::Vsync,
            content_type: oblivion_one::compositor::DrmContentType::Graphics,
            output_generation: 1,
        };
        let adaptive = OutputPresentationStateKey {
            mode: oblivion_one::compositor::OutputPresentationMode::AdaptiveSync,
            ..vsync
        };
        let output_damage = crate::native_output::NativeOutputDamage::empty();
        let transition_required = !kms_presentation_state_is_represented(adaptive, vsync, None);

        assert_eq!(
            composited_primary_admission(
                output_damage.is_empty(),
                false,
                false,
                false,
                transition_required,
            ),
            CompositedPrimaryAdmission::Render
        );

        let already_confirmed = !kms_presentation_state_is_represented(adaptive, adaptive, None);
        assert_eq!(
            composited_primary_admission(
                output_damage.is_empty(),
                false,
                false,
                false,
                already_confirmed,
            ),
            CompositedPrimaryAdmission::NoPrimaryWork
        );
    }

    #[test]
    fn interactive_admission_requires_a_composited_render_decision() {
        for decision in [
            SchedulerDecision::Idle,
            SchedulerDecision::SubmitReady,
            SchedulerDecision::SubmitReadyLate,
            SchedulerDecision::CompleteProtocolOnly,
            SchedulerDecision::WaitForRefresh,
            SchedulerDecision::WaitForBuffer,
            SchedulerDecision::WaitForPageFlip,
            SchedulerDecision::WaitForWorkerQueue,
        ] {
            assert!(!interactive_visual_render_admission_allowed(
                decision,
                NativePresentationPath::CompositedPrimary,
            ));
        }
        assert!(interactive_visual_render_admission_allowed(
            SchedulerDecision::Render,
            NativePresentationPath::CompositedPrimary,
        ));
        assert!(interactive_visual_render_admission_allowed(
            SchedulerDecision::RenderAhead,
            NativePresentationPath::IdleComposited,
        ));
        assert!(!interactive_visual_render_admission_allowed(
            SchedulerDecision::Render,
            NativePresentationPath::DirectPrimary,
        ));
        assert!(!interactive_visual_render_admission_allowed(
            SchedulerDecision::RenderAhead,
            NativePresentationPath::PlaneDelta,
        ));
    }

    #[test]
    fn direct_scanout_preference_controls_candidate_inspection() {
        assert!(!should_inspect_direct_scanout(
            NativeDirectScanoutPreference::Off,
            false,
        ));
        assert!(should_inspect_direct_scanout(
            NativeDirectScanoutPreference::Auto,
            false,
        ));
        assert!(should_inspect_direct_scanout(
            NativeDirectScanoutPreference::Off,
            true,
        ));
    }
}
