use super::*;

impl AtomicEglGbmScanout {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_frame(
        &mut self,
        server: &mut OwnCompositorServer,
        kms_backend: &KmsBackendSelection,
        overlay_worker_active: bool,
        output_transactions: &mut OutputTransactionLedger,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        damage: &NativeOutputDamage,
        resolved_scene: ResolvedNativeFrameScene<'static>,
        render_generation: u64,
        output_epoch: oblivion_one::native::OutputEpochId,
        reservation: PreparedCompositedReservation,
        prepared_presentation: PreparedCompositedPresentationState,
        pacing_mode: NativeOutputPacingMode,
        render_ahead: bool,
        future_primary_limit: u8,
        o1_admission: Option<O1AdmissionObservation>,
        cursor: Option<CursorPlaneAssignment>,
        equivalent_direct_key: Option<DirectScanoutCandidateKey>,
        frozen_cursor_plan: crate::native_output::presentation::plane::FrozenPrimaryCursorPlan,
        frozen_cursor_plane_owner: Option<FrozenCursorPlaneOwner>,
        frozen_cursor_trace_reveal: Option<
            crate::native_output::presentation::plane::CursorRevealTraceSnapshot,
        >,
        dmabuf_gpu_release_safety: DmabufGpuReleaseSafety,
        dmabuf_gpu_release_lease_id: Option<oblivion_one::compositor::DmabufGpuReleaseLeaseId>,
        mut phase_durations: Option<&mut AtomicRenderPhaseDurations>,
    ) -> io::Result<AtomicFrameRenderOutcome> {
        let output_generation = output_epoch.get();
        let presentation_mode = prepared_presentation.mode;
        let content_type = prepared_presentation.content_type;
        let presentation_validation_key = prepared_presentation.validation_key;
        let presentation_state_transition_required =
            prepared_presentation.presentation_state_transition_required;
        if matches!(
            reservation,
            PreparedCompositedReservation::DeferredVrr { .. }
        ) && (presentation_mode != OutputPresentationMode::AdaptiveSync
            || !prepared_presentation.validation_accepted
            || !prepared_presentation.confirmed_state_matches
            || presentation_state_transition_required
            || prepared_presentation.validation_key.is_none()
            || render_ahead
            || o1_admission.is_some()
            || future_primary_limit != 2)
        {
            return Err(io::Error::other(
                "deferred VRR preparation lost admission prerequisites",
            ));
        }
        let mut pacing_mode = pacing_mode;
        let mut render_ahead = render_ahead;
        if presentation_mode.uses_vrr() {
            render_ahead = false;
            pacing_mode = NativeOutputPacingMode::ReactiveDouble;
        }
        let render_damage = damage_for_physical_presentation_state(
            damage,
            presentation_state_transition_required,
            self.width,
            self.height,
        );
        let pacing_mode = if presentation_mode.is_async() {
            NativeOutputPacingMode::ReactiveDouble
        } else {
            pacing_mode
        };
        let slot_acquisition_started = phase_durations.as_ref().map(|_| Instant::now());
        let slot_result = {
            let swapchain = self.swapchain_mut()?;
            swapchain.acquire_render_slot_for_reservation(
                future_primary_limit,
                reservation.frame_reservation(),
            )
        };
        if let (Some(durations), Some(started)) =
            (phase_durations.as_deref_mut(), slot_acquisition_started)
        {
            durations.render_target_preparation_ns = elapsed_nanos(started);
        }
        let slot = slot_result?;
        let (frame_id, pool_generation) = {
            let swapchain = self.swapchain()?;
            (swapchain.next_frame_id(), swapchain.pool_generation())
        };
        let framebuffer_started = phase_durations.as_ref().map(|_| Instant::now());
        let framebuffer_result = self.framebuffer(slot);
        if let (Some(durations), Some(started)) =
            (phase_durations.as_deref_mut(), framebuffer_started)
        {
            durations.render_target_preparation_ns = durations
                .render_target_preparation_ns
                .saturating_add(elapsed_nanos(started));
        }
        let framebuffer_id = match framebuffer_result {
            Ok(framebuffer) => framebuffer.get(),
            Err(error) => {
                self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                return Err(error);
            }
        };
        let mut presentation_samples = resolved_scene
            .surfaces
            .iter()
            .filter_map(|surface| server.presentation_commit_key_for_renderable_surface(surface))
            .collect::<Vec<_>>();
        let hardware_cursor_presentation_key = match frozen_cursor_plan.delivery {
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware => {
                frozen_cursor_plane_owner
                    .as_ref()
                    .and_then(|owner| owner.client_source_key)
                    .and_then(|source_key| {
                        server.presentation_commit_key_for_surface_commit(
                            source_key.surface_id,
                            oblivion_one::compositor::SurfaceCommitSequence(
                                source_key.commit_sequence,
                            ),
                        )
                    })
            }
            crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            | crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden => None,
        };
        let exact_cursor_commit = match frozen_cursor_plan.delivery {
            crate::native_output::presentation::plane::PresentedCursorDelivery::Software => server
                .client_cursor_render_state()
                .map(|cursor| (cursor.surface.surface_id, cursor.surface.commit_sequence)),
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware => {
                hardware_cursor_presentation_key.map(|key| (key.surface_id, key.commit_sequence))
            }
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden => None,
        };
        if frozen_cursor_plan.delivery
            == crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            && let Some((surface_id, commit_sequence)) = exact_cursor_commit
            && let Some(key) =
                server.presentation_commit_key_for_surface_commit(surface_id, commit_sequence)
        {
            presentation_samples.push(key);
        }
        let protocol_batch_id = server
            .take_frame_batch_for_render_with_presentation_samples(frame_id, presentation_samples);
        let transaction_id = match output_transactions.allocate_id() {
            Ok(transaction_id) => transaction_id,
            Err(error) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                return Err(io::Error::other(error));
            }
        };
        let prepare_intent = if render_ahead {
            Some(O1PrepareIntent::from_target(
                reservation.fixed_target().ok_or_else(|| {
                    io::Error::other("variable composited reservation cannot prepare O1")
                })?,
                output_generation,
                self.swapchain()
                    .ok()
                    .and_then(AtomicOutputSwapchain::deferred_o1_predecessor)
                    .ok_or_else(|| {
                        io::Error::other("predictive render-ahead has no exact predecessor")
                    })?,
            ))
        } else {
            None
        };
        let transaction_created_at = MonotonicTimestampNs::new(monotonic_now_ns()?);
        let cursor_visible = matches!(
            &cursor,
            Some(CursorPlaneAssignment::Atomic {
                state: Some(state),
                ..
            }) if state.visible
        );
        let transaction_result = if let Some(intent) = prepare_intent {
            OutputTransaction::composited_deferred_o1(
                self.direct.output_id,
                transaction_id,
                output_generation,
                transaction_created_at,
                intent,
                pacing_mode,
                frame_id,
                render_generation,
                pool_generation,
                slot,
                framebuffer_id,
                cursor,
                protocol_batch_id,
            )
        } else if let Some(target) = reservation.fixed_target() {
            OutputTransaction::composited_with_direct_equivalence(
                self.direct.output_id,
                transaction_id,
                output_generation,
                transaction_created_at,
                target,
                pacing_mode,
                frame_id,
                render_generation,
                pool_generation,
                slot,
                framebuffer_id,
                cursor,
                protocol_batch_id,
                equivalent_direct_key,
            )
        } else if let PreparedCompositedReservation::DeferredVrr { intent } = reservation {
            OutputTransaction::composited_deferred_vrr(
                self.direct.output_id,
                transaction_id,
                output_generation,
                transaction_created_at,
                intent,
                content_type,
                frame_id,
                render_generation,
                pool_generation,
                slot,
                framebuffer_id,
                cursor,
                protocol_batch_id,
                equivalent_direct_key,
            )
        } else if let PreparedCompositedReservation::Variable { reservation } = reservation {
            if render_ahead || o1_admission.is_some() {
                return Err(io::Error::other(
                    "variable composited reservation carried O1 admission state",
                ));
            }
            OutputTransaction::composited_variable_with_direct_equivalence(
                self.direct.output_id,
                transaction_id,
                output_generation,
                transaction_created_at,
                reservation,
                content_type,
                NativeOutputPacingMode::ReactiveDouble,
                frame_id,
                render_generation,
                pool_generation,
                slot,
                framebuffer_id,
                cursor,
                protocol_batch_id,
                equivalent_direct_key,
            )
        } else {
            unreachable!("fixed composited reservation exposes its target")
        };
        let transaction = match transaction_result.and_then(|transaction| {
            transaction.with_presentation_state(presentation_mode, content_type)
        }) {
            Ok(transaction) => transaction
                .with_presentation_validation_key(presentation_validation_key)
                .with_client_cursor_presentation_key(hardware_cursor_presentation_key),
            Err(error) => {
                server.restore_frame_batch_after_render_failure(protocol_batch_id);
                self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                return Err(io::Error::other(error));
            }
        };
        let composite_started_at = MonotonicTimestampNs::new(monotonic_now_ns()?);
        if let Err(error) = output_transactions.insert(transaction) {
            server.restore_frame_batch_after_render_failure(protocol_batch_id);
            self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
            return Err(io::Error::other(error));
        }
        if let Some(batch_id) = take_client_cursor_presentation_feedback_batch(
            server,
            hardware_cursor_presentation_key,
            frozen_cursor_plan.delivery,
            cursor_visible,
        ) {
            if let Err(error) =
                output_transactions.attach_presentation_feedback_batch(transaction_id, batch_id)
            {
                server.restore_presentation_feedback_batch_after_failure(batch_id);
                settle_failed_output_transaction(
                    output_transactions,
                    transaction_id,
                    OutputTransactionFailureStage::RenderPreparation,
                    transaction_created_at,
                    |obligations| {
                        server.restore_frame_batch_after_render_failure(
                            obligations
                                .frame_batch_id()
                                .expect("composited transaction frame"),
                        );
                        self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                return Err(io::Error::other(error));
            }
        }
        server.trace_surface_pipeline_surfaces(
            SurfacePipelineEvent::SceneResolved,
            resolved_scene.surfaces.iter().map(|surface| {
                (
                    surface.surface_id,
                    surface.commit_sequence,
                    Some(surface.buffer_id().get()),
                )
            }),
            Some(protocol_batch_id.get()),
            Some(transaction_id.get()),
            Some(frame_id),
        );
        // This is the estimator's production render boundary. Everything before it may
        // include protocol bookkeeping or diagnostics; everything after it is explicit
        // scene encoding, fence export, and GPU work owned by this output frame.
        let callback_timing = server.frame_callback_timing_for_batch(protocol_batch_id);
        let mut gpu_sampling_started = false;
        let resolved_snapshot = resolved_scene.snapshot_owned();
        let resolved_scene_signature = resolved_scene.scene_identity_signature();
        // Only the worker transport consumes an overlay plan. Synchronous
        // rendering must not pin speculative client buffers.
        let mut overlay_plan = if overlay_worker_active {
            self.freeze_overlay_plan(
                kms_backend, server, frame_id, transaction_id, output_epoch, render_generation,
                pool_generation, framebuffer_id, presentation_mode, frozen_cursor_plan.delivery, &resolved_snapshot,
            )
        } else { None };
        let sampled_hardware_cursor = (frozen_cursor_plan.delivery
            == crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware)
            .then(|| {
                frozen_cursor_plane_owner
                    .as_ref()
                    .and_then(|owner| owner.client_source_key)
                    .map(|source_key| source_key.surface_id)
            })
            .flatten();
        let surface_damage = server.capture_surface_damage_presentation_for_surface_ids_and_commit(
            resolved_scene.surface_ids().chain(sampled_hardware_cursor),
            exact_cursor_commit.or_else(|| {
                frozen_cursor_plane_owner
                    .as_ref()
                    .and_then(|owner| owner.client_source_key)
                    .map(|source_key| {
                        (
                            source_key.surface_id,
                            oblivion_one::compositor::SurfaceCommitSequence(
                                source_key.commit_sequence,
                            ),
                        )
                    })
            }),
        );
        let hardware_cursor_surface_id = (frozen_cursor_plan.delivery
            == crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware)
            .then(|| {
                frozen_cursor_plane_owner
                    .as_ref()
                    .and_then(|owner| owner.client_source_key)
                    .map(|source_key| source_key.surface_id)
            })
            .flatten();
        let cursor_surface_id = match frozen_cursor_plan.delivery {
            crate::native_output::presentation::plane::PresentedCursorDelivery::Software => {
                exact_cursor_commit.map(|(surface_id, _)| surface_id)
            }
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware => {
                hardware_cursor_surface_id
            }
            crate::native_output::presentation::plane::PresentedCursorDelivery::Hidden => None,
        };
        if let Some(surface_id) = cursor_surface_id
            && surface_damage.contains_surface_id(surface_id)
        {
            server.note_client_cursor_surface_sample(
                frozen_cursor_plan.delivery
                    == crate::native_output::presentation::plane::PresentedCursorDelivery::Hardware,
            );
        }
        let render_snapshot_freeze_started = phase_durations.as_ref().map(|_| Instant::now());
        let mut renderer_damage = render_damage.as_renderer_damage(self.width, self.height);
        if self.has_staged_gpu_screencopy() && matches!(renderer_damage, OutputDamage::Empty) {
            // A capture of an unchanged screen still needs a composited slot.
            renderer_damage = OutputDamage::Full;
        }
        let mut frozen_render_frame = FrozenNativeRenderFrame::freeze(
            self.width,
            self.height,
            resolved_scene,
            &*server,
            input_state,
            cursor_mode,
            Some(renderer_damage),
        );
        frozen_render_frame.screencopy_targets =
            std::mem::take(&mut self.staged_screencopy_targets);
        frozen_render_frame.freeze_capture_cursor_overlay(&*server, input_state, cursor_mode);
        // Deliberately qualify only a fixed, non-speculative Vsync frame
        // without software cursor, animation, effects, capture or direct
        // equivalence. The full path stays available on any failed proof.
        if prepare_intent.is_none() && equivalent_direct_key.is_none()
            && presentation_mode == OutputPresentationMode::Vsync
            && reservation.fixed_target().is_some_and(|target| target.is_binding() && !target.estimated)
            && frozen_cursor_plan.delivery != crate::native_output::presentation::plane::PresentedCursorDelivery::Software
            && frozen_cursor_plane_owner.is_none()
            && frozen_render_frame.screencopy_targets.is_empty()
            && frozen_render_frame.scene.effects.is_empty()
            && frozen_render_frame.scene.lifecycle.samples.is_empty()
            && frozen_render_frame.scene.window_preview.is_none()
            && frozen_render_frame.scene.external_overlay_surface_ids.is_empty()
            && !frozen_render_frame.scene.special_workspace_dim.is_active()
            && frozen_render_frame.scene.presentation.opacities.is_empty()
            && frozen_render_frame.scene.presentation.clips.is_empty()
            && frozen_render_frame.scene.workspace_presentation_sample.is_none()
            && frozen_render_frame.scene.special_workspace_presentation.is_none()
            && let Some(plan) = overlay_plan.as_mut()
            && let Some(coverage) = self.prepare_split_primary(server, plan)
        {
            frozen_render_frame.primary_coverage = coverage;
        }
        if let (Some(durations), Some(started)) = (
            phase_durations.as_deref_mut(),
            render_snapshot_freeze_started,
        ) {
            durations.render_snapshot_freeze_ns = elapsed_nanos(started);
        }
        let context = AtomicRenderSettlementContext {
            overlay_plan,
            slot,
            framebuffer_id,
            frame_id,
            transaction_id,
            protocol_batch_id,
            output_epoch,
            render_generation,
            pool_generation,
            reservation,
            prepare_intent,
            o1_admission,
            surface_damage,
            composite_started_at,
            callback_timing,
            hardware_cursor_surface_id,
            frozen_cursor_plan,
            frozen_cursor_plane_owner,
            frozen_cursor_trace_reveal,
            resolved_snapshot,
            resolved_scene_signature,
            presentation_state_transition_required,
            dmabuf_gpu_release_safety,
            dmabuf_gpu_release_lease_id,
            render_target: None,
        };
        let mut context = context;
        let target_preparation_started = phase_durations.as_ref().map(|_| Instant::now());
        let target_request = self.render_target_request(context.slot);
        if let (Some(durations), Some(started)) =
            (phase_durations.as_deref_mut(), target_preparation_started)
        {
            durations.render_target_preparation_ns = durations
                .render_target_preparation_ns
                .saturating_add(elapsed_nanos(started));
        }
        context.render_target = target_request.as_ref().ok().copied();
        if matches!(&self.render_transport, AtomicRenderTransport::Worker(_)) {
            let Some(target) = context.render_target else {
                let error = target_request.expect_err("missing target preserves its error");
                return self.settle_render_completion(
                    context,
                    frozen_render_frame,
                    Err(error),
                    false,
                    None,
                    server,
                    output_transactions,
                );
            };
            let (controls_before, control_epoch) = self.take_render_controls_for_job()?;
            let job_id = RenderWorkerJobId::new(transaction_id.get())
                .ok_or_else(|| io::Error::other("output transaction ID is zero"))?;
            let dispatch_at_ns = monotonic_now_ns()?;
            let need_no_visual_release_fence = context.dmabuf_gpu_release_lease_id.is_some()
                && server.frame_batch_dmabuf_release_count(protocol_batch_id) > 0
                && context
                    .dmabuf_gpu_release_safety
                    .permits_compositor_gpu_release();
            let identity = AtomicRenderWorkerIdentity {
                job_id,
                frame_id,
                transaction_id,
                output_epoch,
                render_generation,
                control_epoch,
                target,
            };
            let job = AtomicRenderWorkerJob {
                job_id,
                frame_id,
                transaction_id,
                output_epoch,
                render_generation,
                target,
                frozen_frame: frozen_render_frame,
                need_no_visual_release_fence,
                dispatch_at_ns,
                required_control_epoch: control_epoch,
                controls_before,
            };
            let dispatch = self
                .render_worker_mut()
                .ok_or_else(|| io::Error::other("worker transport disappeared"))?
                .try_dispatch_render(job);
            return match dispatch {
                Ok(()) => Ok(AtomicFrameRenderOutcome::WorkerDispatched { identity, context }),
                Err(job) => {
                    self.pending_render_controls = job.controls_before;
                    self.settle_render_completion(
                        context,
                        job.frozen_frame,
                        Err(io::Error::other(
                            "render worker rejected a serialized frame command",
                        )),
                        false,
                        None,
                        server,
                        output_transactions,
                    )
                }
            };
        }
        let render_outcome = if let Some(target) = context.render_target {
            self.render_to_slot(
                target,
                context.frame_id,
                &mut frozen_render_frame,
                &mut gpu_sampling_started,
                phase_durations.as_deref_mut(),
            )
        } else {
            Err(target_request.expect_err("missing render target retains its error"))
        };
        self.settle_render_completion(
            context,
            frozen_render_frame,
            render_outcome,
            gpu_sampling_started,
            None,
            server,
            output_transactions,
        )
    }
}
