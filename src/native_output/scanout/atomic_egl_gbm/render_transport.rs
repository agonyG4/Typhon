use super::*;

impl AtomicEglGbmScanout {
    pub(super) fn queue_render_control(&mut self, control: AtomicRenderControl) -> io::Result<()> {
        queue_render_control_parts(
            &mut self.render_transport,
            &mut self.pending_render_controls,
            &mut self.render_control_epoch,
            &mut self.render_control_overflowed,
            &mut self.coalesced_render_control_revisions,
            &mut self.peak_pending_render_control_depth,
            control,
        )
    }

    pub(super) fn take_render_controls_for_job(
        &mut self,
    ) -> io::Result<(Vec<SequencedRenderControl>, u64)> {
        take_pending_render_controls_for_job(
            &mut self.pending_render_controls,
            self.render_control_epoch,
            self.render_control_overflowed,
        )
    }

    pub(super) fn render_worker(&self) -> Option<&AtomicRenderWorkerHandle> {
        match &self.render_transport {
            AtomicRenderTransport::Synchronous(_) => None,
            AtomicRenderTransport::Worker(worker) => Some(worker),
        }
    }

    #[cfg(feature="wallpaper-runtime")]
    pub(in crate::native_output::scanout) fn service_wallpaper_selection(&mut self,output:u64,background:Option<(u32,u32,u32)>)->bool{
        match &mut self.render_transport{
            AtomicRenderTransport::Synchronous(domain)=>domain.service_wallpaper_selection(output,background).is_ok(),
            AtomicRenderTransport::Worker(worker)=>worker.try_wallpaper_selection(output,background),
        }
    }
    #[cfg(feature = "wallpaper-runtime")]
    pub(in crate::native_output::scanout) fn service_wallpaper_pointer(
        &mut self,
        output: u64,
        sample: crate::egl_renderer::wallpaper::PointerSample,
        dispatch: crate::egl_renderer::wallpaper::PointerDispatch,
    ) -> bool {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.service_wallpaper_pointer(output, sample, dispatch);
                true
            }
            AtomicRenderTransport::Worker(worker) => {
                worker.try_wallpaper_pointer(output, sample, dispatch)
            }
        }
    }

    pub(crate) fn set_gpu_memory_pressure(
        &mut self,
        level: crate::gpu_residency::GpuMemoryPressure,
        now: std::time::Instant,
    ) -> bool {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.set_gpu_memory_pressure(level, now);
                true
            }
            AtomicRenderTransport::Worker(worker) => worker.try_gpu_memory_pressure(level, now),
        }
    }

    pub(crate) fn next_effect_scratch_maintenance_deadline(&self) -> Option<std::time::Instant> {
        match &self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => reactor_scratch_maintenance_deadline(
                AtomicRenderTransportKind::Synchronous,
                domain.next_scratch_maintenance_deadline(),
            ),
            AtomicRenderTransport::Worker(_) => {
                reactor_scratch_maintenance_deadline(AtomicRenderTransportKind::Worker, None)
            }
        }
    }

    pub(crate) fn maintain_effect_scratch(&mut self, now: std::time::Instant) -> io::Result<()> {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                if !domain
                    .next_scratch_maintenance_deadline()
                    .is_some_and(|deadline| deadline <= now)
                {
                    return Ok(());
                }
                domain.maintain_effect_scratch(now)?;
            }
            AtomicRenderTransport::Worker(_) => {}
        }
        Ok(())
    }

    pub(crate) fn effect_scratch_residency_snapshot(
        &self,
    ) -> Option<crate::gpu_residency::EffectScratchResidencyLiveSnapshot> {
        match &self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.effect_scratch_residency_snapshot()
            }
            AtomicRenderTransport::Worker(worker) => worker.scratch_residency_snapshot(),
        }
    }

    pub(super) fn render_worker_mut(&mut self) -> Option<&mut AtomicRenderWorkerHandle> {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(_) => None,
            AtomicRenderTransport::Worker(worker) => Some(worker),
        }
    }

    pub(crate) fn render_worker_event_fd(&self) -> Option<i32> {
        self.render_worker().map(AtomicRenderWorkerHandle::event_fd)
    }

    pub(crate) fn render_worker_busy(&self) -> bool {
        self.render_worker()
            .is_some_and(AtomicRenderWorkerHandle::busy)
    }

    pub(crate) fn render_worker_active(&self) -> bool {
        matches!(&self.render_transport, AtomicRenderTransport::Worker(_))
    }

    pub(crate) fn render_target_request(
        &self,
        slot: OutputSlotId,
    ) -> io::Result<RenderTargetRequest> {
        let presentation_serial = self
            .swapchain
            .as_ref()
            .map_or(0, AtomicOutputSwapchain::presentation_serial);
        self.physical_pool
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit physical output pool is unavailable"))?
            .render_target_request(slot, presentation_serial)
    }

    pub(crate) fn reserve_cursor_gpu_backing(
        &mut self, server: &mut OwnCompositorServer, size: oblivion_one::render_backend::buffer::BufferSize,
    ) -> io::Result<crate::native_output::output::cursor_gpu_pool::CursorGpuReservation> {
        let generation = self.direct.drm_session_generation;
        let device = self._physical_device.as_ref().ok_or_else(|| io::Error::other("cursor GBM device unavailable"))?;
        self.cursor_gpu_pool.get_or_insert_with(|| crate::native_output::output::cursor_gpu_pool::CursorGpuPool::new(generation))
            .reserve_gbm(generation,size,device,server,&mut self.direct.framebuffer_cache)
    }

    pub(crate) fn try_dispatch_cursor_gpu(&mut self, command: crate::native_output::scanout::CursorGpuWorkerCommand) -> Result<(), crate::native_output::scanout::CursorGpuWorkerCommand> {
        match self.render_worker_mut() { Some(worker)=>worker.try_dispatch_cursor_gpu(command), None=>Err(command) }
    }

    pub(crate) fn try_take_render_worker_event(
        &mut self,
    ) -> io::Result<Option<AtomicRenderWorkerEvent>> {
        self.render_worker_mut()
            .map_or(Ok(None), AtomicRenderWorkerHandle::try_take_event)
    }

    pub(crate) fn finish_render_work(&self) {
        if let AtomicRenderTransport::Synchronous(domain) = &self.render_transport {
            domain.finish_render_work();
        }
    }

    pub(crate) fn import_scaled_probe_framebuffer(
        &self,
        candidate: &oblivion_one::compositor::DirectScanoutProbeCandidate,
    ) -> io::Result<std::sync::Arc<ImportedDirectFramebuffer>> {
        self.direct
            .framebuffer_cache
            .import_for_probe(&candidate.buffer_identity, &candidate.buffer)
    }

    pub(crate) fn lifecycle_animation_available(&self) -> bool {
        self.lifecycle_animation_available
    }

    pub(crate) fn squash_animation_available(&self) -> bool {
        self.squash_animation_available
    }

    pub(crate) fn reload_trusted_effect_registry(
        &mut self,
        registry: &oblivion_one::effects::TrustedEffectRegistry,
        manifest: oblivion_one::effects::EffectManifest,
    ) -> Result<
        std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        oblivion_one::effects::RegistryReloadError,
    > {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.reload_trusted_effect_registry(registry, manifest)
            }
            AtomicRenderTransport::Worker(_) => Err(
                oblivion_one::effects::RegistryReloadError::ReservedSystemEffectName(
                    "trusted effect reload requires an asynchronous render-worker response"
                        .to_string(),
                ),
            ),
        }
    }

    pub(crate) fn publish_material_effect_generation(
        &mut self,
        generation: &oblivion_one::effects::EffectRegistryGeneration,
    ) {
        let _ = self.queue_render_control(AtomicRenderControl::PublishMaterialEffectGeneration(
            generation.clone(),
        ));
    }

    pub(crate) fn publish_effect_registry_generation(
        &mut self,
        generation: oblivion_one::effects::EffectRegistryGeneration,
    ) -> Result<(), oblivion_one::effects::RegistryReloadError> {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.publish_effect_registry_generation(generation)
            }
            AtomicRenderTransport::Worker(_) => Err(
                oblivion_one::effects::RegistryReloadError::ReservedSystemEffectName(
                    "trusted effect generation publication requires its asynchronous worker response"
                        .to_string(),
                ),
            ),
        }
    }

    pub(crate) fn set_cursor_image(
        &mut self,
        image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) {
        let _ = self.queue_render_control(AtomicRenderControl::SetCursorImage(image));
    }

    pub(crate) fn invalidate_presented_damage_history(&mut self) {
        let _ = self.queue_render_control(AtomicRenderControl::InvalidatePresentedDamageHistory);
    }

    pub(crate) fn queue_presented_damage_history_invalidation(&mut self) -> io::Result<()> {
        self.queue_render_control(AtomicRenderControl::InvalidatePresentedDamageHistory)
    }
}
