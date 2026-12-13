use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn composited_presentation_validation_key(
        &self,
        output_generation: u64,
        presentation_mode: OutputPresentationMode,
        cursor_visible: bool,
        cursor_state: Option<AtomicCursorVisualState>,
        cursor_transition_pending: bool,
        non_primary_plane_active: bool,
        explicit_sync_ready: bool,
        content_type: oblivion_one::compositor::DrmContentType,
        acquire_strategy: u8,
    ) -> Option<CompositedPresentationValidationKey> {
        (self.async_output_generation == output_generation
            && (!presentation_mode.is_async()
                || (self.async_page_flip_capable && self.async_format_capable)))
            .then_some(CompositedPresentationValidationKey::new(
                self.direct.output_id,
                output_generation,
                self.async_crtc_id,
                self.async_primary_plane_id,
                self.format_modifier,
                presentation_mode,
                acquire_strategy,
                cursor_visible,
                cursor_state,
                cursor_transition_pending,
                non_primary_plane_active,
                explicit_sync_ready,
                content_type,
            ))
    }

    fn resolve_connector_content_type(&self, requested: DrmContentType) -> DrmContentType {
        if self.connector_content_types.contains(&requested) {
            requested
        } else {
            DrmContentType::Graphics
        }
    }

    fn effective_presentation_for_scene(
        &self,
        server: &OwnCompositorServer,
        output_generation: u64,
        pacing_mode: NativeOutputPacingMode,
        async_policy_inputs: AtomicAsyncPolicyInputs,
        cursor_visible: bool,
        vrr_policy: VrrPolicy,
    ) -> (DrmContentType, EffectivePresentation, bool) {
        let metadata = server
            .fullscreen_tree_presentation_metadata()
            .unwrap_or_default();
        let metrics = server.fullscreen_render_plan_metrics();
        let (vrr_policy, vrr_owner) = server.vrr_scene_policy(vrr_policy, metrics);
        let content_type = self.resolve_connector_content_type(metadata.content_type.drm_value());
        let effective = EffectivePresentation::decide(
            TearingPolicy::configured(),
            vrr_policy,
            metadata,
            AsyncEligibility {
                solitary_fullscreen: metrics.solitary_tree_active,
                async_hint: metadata.hint.is_async(),
                backend_capable: self.async_page_flip_capable,
                async_format_supported: self.async_format_capable,
                output_generation_qualified: self.async_output_generation == output_generation,
                explicit_sync_ready: self.swapchain.is_some(),
                commit_timing_safe: pacing_mode == NativeOutputPacingMode::ReactiveDouble,
                kms_lane_free: async_policy_inputs.kms_lane_free,
                async_test_only_accepted: true,
                modeset_required: content_type
                    != async_policy_inputs
                        .confirmed_presentation_state
                        .content_type,
                cursor_visible,
                cursor_transition_pending: async_policy_inputs.cursor_transition_pending,
                non_primary_plane_active: self.direct.overlay_planes_may_need_retirement(),
                ..AsyncEligibility::default()
            },
            VrrEligibility {
                auto_candidate: vrr_owner.is_some(),
                backend_capable: true,
                connector_capable: self.vrr_connector_capable,
                crtc_property_available: self.vrr_crtc_property_available,
                output_generation_qualified: self.async_output_generation == output_generation,
                exact_kms_qualified: !self.vrr_generation_rejected(output_generation),
                transition_supported: true,
                cadence_unstable: self.vrr_cadence_unstable,
            },
        );
        (content_type, effective, metrics.fullscreen_composition_active)
    }

    pub(crate) fn prepare_composited_presentation_state(
        &self,
        server: &OwnCompositorServer,
        output_generation: u64,
        pacing_mode: NativeOutputPacingMode,
        async_policy_inputs: AtomicAsyncPolicyInputs,
        cursor: Option<&CursorPlaneAssignment>,
        vrr_policy: VrrPolicy,
    ) -> PreparedCompositedPresentationState {
        let cursor_visible = matches!(
            cursor,
            Some(CursorPlaneAssignment::Atomic {
                state: Some(state),
                ..
            }) if state.visible
        );
        let cursor_state = match cursor {
            Some(CursorPlaneAssignment::Atomic { state, .. }) => state.clone(),
            Some(CursorPlaneAssignment::Unchanged | CursorPlaneAssignment::Disabled) | None => None,
        };
        let (content_type, effective_presentation, fullscreen) = self.effective_presentation_for_scene(
            server,
            output_generation,
            pacing_mode,
            async_policy_inputs,
            cursor_visible,
            vrr_policy,
        );
        let mut mode = effective_presentation.mode;
        let mut policy_pacing_mode = pacing_mode;
        if mode.uses_vrr() {
            policy_pacing_mode = NativeOutputPacingMode::ReactiveDouble;
        }
        let acquire_strategy = match policy_pacing_mode {
            NativeOutputPacingMode::ReactiveDouble => 0,
            NativeOutputPacingMode::PredictiveTriple => 1,
        };
        let mut vrr_blocker = effective_presentation.vrr_blocker;
        let mut async_blocker = effective_presentation.async_blocker;
        let mut combination_blocker = None;
        if mode != OutputPresentationMode::Vsync
            && let Some(mut rejected_key) = self.composited_presentation_validation_key(
                output_generation,
                mode,
                cursor_visible,
                cursor_state.clone(),
                async_policy_inputs.cursor_transition_pending,
                false,
                self.swapchain.is_some(),
                content_type,
                acquire_strategy,
            )
            && self.presentation_validation_is_rejected(rejected_key)
        {
            match mode {
                OutputPresentationMode::AdaptiveAsync => {
                    rejected_key.presentation_mode = OutputPresentationMode::AdaptiveSync;
                    let adaptive_sync_key = rejected_key;
                    rejected_key.presentation_mode = OutputPresentationMode::Async;
                    let async_key = rejected_key;
                    (mode, vrr_blocker, async_blocker, combination_blocker) =
                        atomic_egl_gbm_transactions::adaptive_async_fallback_diagnostics(
                            self.presentation_validation_is_accepted(adaptive_sync_key),
                            self.presentation_validation_is_accepted(async_key),
                        );
                }
                OutputPresentationMode::AdaptiveSync => {
                    mode = OutputPresentationMode::Vsync;
                    vrr_blocker = Some(VrrBlocker::ExactKmsQualificationRejected);
                }
                OutputPresentationMode::Async => {
                    mode = OutputPresentationMode::Vsync;
                    async_blocker = Some(AsyncBlocker::AsyncTestOnlyRejected);
                }
                OutputPresentationMode::Vsync => {}
            }
        }
        let validation_key = (mode != OutputPresentationMode::Vsync)
            .then(|| {
                self.composited_presentation_validation_key(
                    output_generation,
                    mode,
                    cursor_visible,
                    cursor_state,
                    async_policy_inputs.cursor_transition_pending,
                    false,
                    self.swapchain.is_some(),
                    content_type,
                    acquire_strategy,
                )
            })
            .flatten();
        let validation_accepted =
            validation_key.is_some_and(|key| self.presentation_validation_is_accepted(key));
        let desired_state = OutputPresentationStateKey {
            mode,
            content_type,
            output_generation,
        };
        let confirmed_state_matches =
            async_policy_inputs.confirmed_presentation_state == desired_state;
        let presentation_state_transition_required = !kms_presentation_state_is_represented(
            desired_state,
            async_policy_inputs.confirmed_presentation_state,
            async_policy_inputs.pending_presentation_state,
        );
        NativePerfLogger::from_env().log("native.output_presentation_policy", || {
            vec![
                NativePerfField::str("configured_policy", vrr_policy.as_str()),
                NativePerfField::bool("drm_connector_capable", self.vrr_connector_capable),
                NativePerfField::bool(
                    "crtc_vrr_property_available",
                    self.vrr_crtc_property_available,
                ),
                NativePerfField::str("effective_mode", mode.as_str()),
                NativePerfField::str(
                    "vrr_blocker",
                    vrr_blocker.map_or("none", VrrBlocker::as_str),
                ),
                NativePerfField::str(
                    "async_blocker",
                    async_blocker.map_or("none", AsyncBlocker::as_str),
                ),
                NativePerfField::str("combination_blocker", combination_blocker.unwrap_or("none")),
                NativePerfField::u64("output_generation", output_generation),
            ]
        });
        PreparedCompositedPresentationState {
            fullscreen,
            mode,
            content_type,
            validation_key,
            validation_accepted,
            confirmed_state_matches,
            presentation_state_transition_required,
            vrr_blocker,
            async_blocker,
            combination_blocker,
            acquire_strategy,
        }
    }

    pub(crate) fn presentation_validation_is_accepted(
        &self,
        key: CompositedPresentationValidationKey,
    ) -> bool {
        self.presentation_validation_accepted.contains(&key)
    }

    pub(crate) fn presentation_validation_is_rejected(
        &self,
        key: CompositedPresentationValidationKey,
    ) -> bool {
        self.presentation_validation_rejected.contains(&key)
    }

    pub(crate) fn note_composited_presentation_validation(
        &mut self,
        key: CompositedPresentationValidationKey,
        accepted: bool,
    ) {
        if accepted {
            self.presentation_validation_rejected.remove(&key);
            self.presentation_validation_accepted.insert(key);
        } else {
            self.presentation_validation_accepted.remove(&key);
            self.presentation_validation_rejected.insert(key);
        }
    }

    /// Records a VRR lower-bound violation; returns whether repeated
    /// violations rejected VRR for the output generation.
    pub(crate) fn note_variable_pageflip_violation(
        &mut self,
        output_generation: u64,
        observed_at_ns: u64,
    ) -> bool {
        self.async_output_generation == output_generation
            && self
                .variable_pageflip_qualification
                .note_violation(output_generation, observed_at_ns)
    }

    /// Records a composited decision for the doctor. Called only for cycles
    /// that admitted primary work, so the counters follow frames rather than
    /// reactor wakeups.
    pub(crate) fn record_composited_presentation_decision(
        &self,
        prepared: &PreparedCompositedPresentationState,
    ) {
        self.presentation_decisions
            .record(super::presentation_decisions::PresentationDecision {
                path: super::presentation_decisions::PresentationDecisionPath::Composited,
                mode: prepared.mode,
                content_type: prepared.content_type,
                fullscreen: prepared.fullscreen,
                vrr_blocker: prepared.vrr_blocker,
                async_blocker: prepared.async_blocker,
            });
    }

    /// Doctor detail for the last presentation-mode decision.
    pub(crate) fn presentation_decision_detail(&self) -> String {
        self.presentation_decisions.detail()
    }

    pub(crate) fn invalidate_direct_validation_cache(&mut self) {
        self.direct.invalidate_direct_validation_cache();
    }
}
