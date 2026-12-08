use super::*;

impl AtomicEglGbmScanout {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_render_completion(
        &mut self,
        context: AtomicRenderSettlementContext,
        frozen_render_frame: FrozenNativeRenderFrame,
        render_outcome: io::Result<AtomicSlotRenderOutcome>,
        gpu_sampling_started: bool,
        release_fence_from_worker: Option<NativeRenderFence>,
        server: &mut OwnCompositorServer,
        output_transactions: &mut OutputTransactionLedger,
    ) -> io::Result<AtomicFrameRenderOutcome> {
        let mut frozen_render_frame = frozen_render_frame;
        self.reclaim_screencopy_targets(&mut frozen_render_frame);
        let AtomicRenderSettlementContext {
            mut overlay_plan,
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
            render_target: _,
        } = context;
        let output_generation = output_epoch.get();
        let resolved_scene = &frozen_render_frame.scene;
        let parts = match render_outcome {
            Ok(AtomicSlotRenderOutcome::Rendered(parts)) => *parts,
            Ok(AtomicSlotRenderOutcome::Skipped {
                slot,
                reason,
                render_us,
            }) => {
                if presentation_state_transition_required {
                    if gpu_sampling_started {
                        // A renderer skip can still follow partial GLES work.
                        // Complete it before restoring any sampled client
                        // buffers or recycling this compositor slot.
                        self.finish_render_work();
                    }
                    settle_failed_output_transaction(
                        output_transactions,
                        transaction_id,
                        if gpu_sampling_started {
                            OutputTransactionFailureStage::RenderExecution
                        } else {
                            OutputTransactionFailureStage::RenderPreparation
                        },
                        MonotonicTimestampNs::new(monotonic_now_ns()?),
                        |obligations| {
                            restore_presentation_feedback_obligation(server, obligations);
                            let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                                io::Error::other(
                                    "presentation-state retry transaction has no frame batch",
                                )
                            })?;
                            server.set_frame_batch_surface_damage(batch_id, surface_damage);
                            server.restore_frame_batch_after_render_failure(batch_id);
                            if gpu_sampling_started {
                                self.complete_unpresented_render(slot)?;
                            } else {
                                self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                            }
                            Ok(())
                        },
                    )
                    .map_err(|error| io::Error::other(error.to_string()))?;
                    return Ok(AtomicFrameRenderOutcome::RetryPresentationState { render_us });
                }
                let release_fence = if dmabuf_gpu_release_lease_id.is_some()
                    && server.frame_batch_dmabuf_release_count(protocol_batch_id) > 0
                    && dmabuf_gpu_release_safety.permits_compositor_gpu_release()
                {
                    release_fence_from_worker.or_else(|| self.create_render_fence().ok())
                } else {
                    None
                };
                let settle_result = settle_no_visual_change_output_transaction(
                    output_transactions,
                    transaction_id,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("skipped render transaction has no frame batch")
                        })?;
                        self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                        restore_presentation_feedback_obligation(server, obligations);
                        server.set_frame_batch_surface_damage(batch_id, surface_damage);
                        if let (Some(lease_id), Some(_)) =
                            (dmabuf_gpu_release_lease_id, release_fence.as_ref())
                        {
                            server.transfer_frame_batch_dmabuf_releases_to_pending_gpu_lease(
                                batch_id, lease_id,
                            );
                        }
                        server.complete_no_visual_change_frame_batch(batch_id);
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()));
                if let Err(error) = settle_result {
                    if let Some(lease_id) = dmabuf_gpu_release_lease_id {
                        server.requeue_dmabuf_gpu_release_lease(lease_id);
                    }
                    return Err(error);
                }
                return Ok(AtomicFrameRenderOutcome::Skipped {
                    reason,
                    render_us,
                    dmabuf_gpu_release: dmabuf_gpu_release_lease_id.zip(release_fence),
                });
            }
            Ok(AtomicSlotRenderOutcome::LifecycleFallback {
                fallbacks,
                render_us,
            }) => {
                // The lifecycle renderer may have sampled client dmabufs or
                // partially written the acquired scanout framebuffer before
                // reporting a recoverable representation fallback. If GLES
                // work started, complete it before restoring frame ownership
                // or recycling the slot.
                if gpu_sampling_started {
                    self.finish_render_work();
                }
                settle_failed_output_transaction(
                    output_transactions,
                    transaction_id,
                    OutputTransactionFailureStage::RenderExecution,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        restore_presentation_feedback_obligation(server, obligations);
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("lifecycle fallback transaction has no frame batch")
                        })?;
                        server.restore_frame_batch_after_render_failure(batch_id);
                        self.complete_unpresented_render(slot)?;
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                return Ok(AtomicFrameRenderOutcome::LifecycleFallback {
                    fallbacks,
                    render_us,
                });
            }
            Err(error) => {
                if gpu_sampling_started {
                    self.finish_render_work();
                }
                let failure_stage = if gpu_sampling_started {
                    OutputTransactionFailureStage::RenderExecution
                } else {
                    OutputTransactionFailureStage::RenderPreparation
                };
                settle_failed_output_transaction(
                    output_transactions,
                    transaction_id,
                    failure_stage,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        if gpu_sampling_started {
                            discard_presentation_feedback_obligation(server, obligations);
                        } else {
                            restore_presentation_feedback_obligation(server, obligations);
                        }
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("render failure transaction has no frame batch")
                        })?;
                        if gpu_sampling_started {
                            server.discard_frame_batch(
                                batch_id,
                                FrameBatchDiscardReason::FatalOutputFailure,
                            );
                            let _ = self.swapchain_mut()?.quarantine_rendering(
                                None,
                                OutputQuarantineReason::PostDrawRenderFailure,
                            );
                        } else {
                            server.restore_frame_batch_after_render_failure(batch_id);
                            self.swapchain_mut()?.cancel_render_before_gpu(slot)?;
                        }
                        server.cancel_lifecycle_precapture_after_render_failure();
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                return Err(error);
            }
        };
        let render_us = parts.render_us;
        let lifecycle_snapshot =
            oblivion_one::window_lifecycle_animation::LifecycleFrameSnapshot::qualified_from_sample(
                &resolved_scene.lifecycle,
                &parts.lifecycle_evidence,
            );
        server.trace_surface_pipeline_surfaces(
            SurfacePipelineEvent::SceneSampled,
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
        server.trace_surface_pipeline_surfaces(
            SurfacePipelineEvent::OutputFrameRendered,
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
        let repaint_stats = parts.stats;
        let special_workspace_debug_plan = special_workspace_frame_debug_enabled().then(|| {
            let plan = parts.scene_commit.repaint_plan();
            format!(
                "mode={:?} age={:?} fallback={:?} render_damage={:?} repair_damage={:?}",
                plan.mode,
                plan.buffer_age,
                plan.fallback_reason,
                plan.render_damage,
                plan.repair_damage
            )
        });
        let render_damage_signature = parts
            .scene_commit
            .repaint_plan()
            .render_damage
            .identity_signature();
        let repair_damage_signature = parts
            .scene_commit
            .repaint_plan()
            .repair_damage
            .identity_signature();
        let rendered_at = MonotonicTimestampNs::new(monotonic_now_ns()?);
        if parts.scene_commit.primary_is_complete() && let Some(plan) = overlay_plan.as_mut() {
            plan.release_required_if_complete();
        }
        let frame = RenderedOutputFrame {
            overlay_plan,
            output_id: self.direct.output_id,
            id: frame_id,
            transaction_id,
            slot,
            framebuffer_id: FramebufferId::new(framebuffer_id)
                .ok_or_else(|| io::Error::other("atomic output framebuffer ID is zero"))?,
            render_generation,
            pool_generation,
            reservation: prepare_intent.map_or(
                reservation.frame_reservation(),
                crate::native_output::presentation::transaction::FramePresentationReservation::DeferredO1,
            ),
            presentation_timing: reservation.presentation_timing(rendered_at),
            render_fence: parts.render_fence,
            fence_timing_evidence: None,
            scene_commit: parts.scene_commit,
            surface_damage,
            protocol_batch_id,
            composite_started_at,
            rendered_at,
            deferred_o1_binding_timing: None,
            client_commit_ns: callback_timing.map(|timing| timing.commit_ns),
            callback_reaction_ns: callback_timing.and_then(|timing| timing.reaction_ns),
            callback_admission_ns: callback_timing.and_then(|timing| timing.admission_ns),
            callback_surface_id: callback_timing.map(|timing| timing.surface_id),
            hardware_cursor_surface_id,
            cpu_prepass_duration_ns: 0,
            cpu_encode_duration_ns: parts.render_us.saturating_mul(1_000),
            frozen_cursor_plan,
            frozen_cursor_plane_owner,
            frozen_cursor_trace_reveal,
            o1_admission,
        };
        let framebuffer_slot = frame.slot.get();
        match self.swapchain_mut()?.finish_render_owned(frame) {
            Ok(frame_id) => {
                if prepare_intent.is_some()
                    || matches!(
                        reservation,
                        PreparedCompositedReservation::DeferredVrr { .. }
                    )
                {
                    output_transactions.mark_ready_unbound(transaction_id, rendered_at)
                } else {
                    output_transactions.mark_ready(transaction_id, rendered_at)
                }
                .map_err(io::Error::other)?;
                let (deferred_o1_binding_advanced_intervals, deferred_o1_binding_failure) =
                    if prepare_intent.is_some() {
                        match self.bind_ready_deferred_o1(
                            output_transactions,
                            output_generation,
                            rendered_at,
                        )? {
                            DeferredO1BindingResult::NotReady
                            | DeferredO1BindingResult::WaitingForPredecessor => (None, None),
                            DeferredO1BindingResult::Bound { advanced_intervals } => {
                                (Some(advanced_intervals), None)
                            }
                            DeferredO1BindingResult::Stale(failure) => (None, Some(failure)),
                        }
                    } else {
                        (None, None)
                    };
                if let Some(sample) = resolved_scene.workspace_presentation_sample.as_ref()
                    && sample.mathematically_settled
                {
                    server.retire_workspace_presentation_if_rendered(sample);
                }
                // Each special track retires on its own once its settled
                // sample is rendered, so one settling track never holds another.
                let special_workspace_retired = resolved_scene
                    .special_workspace_presentation
                    .as_ref()
                    .is_some_and(|sample| {
                        server.retire_special_workspace_presentation_if_rendered(sample)
                    });
                if let Some(plan) = special_workspace_debug_plan.as_deref() {
                    log_special_workspace_frame(
                        server,
                        frame_id,
                        &resolved_scene,
                        plan,
                        special_workspace_retired,
                    );
                }
                server.admit_rendered_frame_callbacks(protocol_batch_id);
                Ok(AtomicFrameRenderOutcome::Rendered {
                    frame_id,
                    transaction_id,
                    protocol_batch_id,
                    render_us,
                    repaint_stats,
                    lifecycle_snapshot,
                    resolved_snapshot,
                    resolved_scene_signature,
                    render_damage_signature,
                    repair_damage_signature,
                    framebuffer_slot,
                    deferred_o1_binding_advanced_intervals,
                    deferred_o1_binding_failure,
                })
            }
            Err(error) => {
                settle_failed_output_transaction(
                    output_transactions,
                    transaction_id,
                    OutputTransactionFailureStage::RenderExecution,
                    MonotonicTimestampNs::new(monotonic_now_ns()?),
                    |obligations| {
                        discard_presentation_feedback_obligation(server, obligations);
                        let batch_id = obligations.frame_batch_id().ok_or_else(|| {
                            io::Error::other("ready ownership failure has no frame batch")
                        })?;
                        server.discard_frame_batch(
                            batch_id,
                            FrameBatchDiscardReason::FatalOutputFailure,
                        );
                        Ok(())
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
                Err(error)
            }
        }
    }
}
