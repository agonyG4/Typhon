use super::*;

impl AtomicEglGbmScanout {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_to_slot(
        &mut self,
        target: RenderTargetRequest,
        frame_id: u64,
        frozen_frame: &mut FrozenNativeRenderFrame,
        gpu_sampling_started: &mut bool,
        phase_durations: Option<&mut AtomicRenderPhaseDurations>,
    ) -> io::Result<AtomicSlotRenderOutcome> {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => domain.render_to_slot(
                target,
                frame_id,
                frozen_frame,
                gpu_sampling_started,
                phase_durations,
            ),
            AtomicRenderTransport::Worker(_) => Err(io::Error::other(
                "worker transport requires reactor-owned render dispatch",
            )),
        }
    }

    pub(crate) fn render_initial_frame(
        &mut self,
        target: RenderTargetRequest,
        frame_id: u64,
        frozen_frame: FrozenNativeRenderFrame,
    ) -> io::Result<(AtomicSlotRenderOutcome, FrozenNativeRenderFrame)> {
        if matches!(&self.render_transport, AtomicRenderTransport::Worker(_)) {
            let (controls_before, required_control_epoch) = self.take_render_controls_for_job()?;
            return self
                .render_worker_mut()
                .ok_or_else(|| io::Error::other("render worker disappeared during bootstrap"))?
                .render_initial_frame(AtomicRenderWorkerInitialFrame {
                    target,
                    frame_id,
                    frozen_frame,
                    required_control_epoch,
                    controls_before,
                });
        }
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                let mut frozen_frame = frozen_frame;
                let mut gpu_sampling_started = false;
                let result = domain.render_to_slot(
                    target,
                    frame_id,
                    &mut frozen_frame,
                    &mut gpu_sampling_started,
                    None,
                );
                if !matches!(&result, Ok(AtomicSlotRenderOutcome::Rendered(_)))
                    && gpu_sampling_started
                {
                    domain.finish_render_work();
                }
                result.map(|outcome| (outcome, frozen_frame))
            }
            AtomicRenderTransport::Worker(_) => unreachable!("worker handled before sync borrow"),
        }
    }

    /// Capture the published scene without acquiring a physical output slot.
    /// The normal Atomic context is made current, but no KMS or swapchain
    /// state participates in this operation.
    pub(crate) fn capture_scene(
        &mut self,
        resolved_scene: ResolvedNativeFrameScene<'static>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        let mut frozen_frame = self.freeze_capture_frame(
            resolved_scene,
            server,
            input_state,
            cursor_mode,
            include_cursor,
        );
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => domain.capture_scene(&mut frozen_frame),
            AtomicRenderTransport::Worker(_) => Err(io::Error::other(
                "screen capture must be admitted as a render-worker operation",
            )),
        }
    }

    pub(crate) fn freeze_capture_frame(
        &self,
        resolved_scene: ResolvedNativeFrameScene<'static>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        include_cursor: bool,
    ) -> FrozenNativeRenderFrame {
        FrozenNativeRenderFrame::freeze(
            self.width,
            self.height,
            resolved_scene,
            server,
            input_state,
            cursor_mode,
            Some(OutputDamage::Full),
        )
        .with_capture_cursor(include_cursor)
    }

    pub(crate) fn capture_window_dmabuf(
        &mut self,
        mut frozen_frame: FrozenNativeRenderFrame,
        target: &crate::native_output::screen_capture::WindowCaptureDmabuf,
    ) -> io::Result<()> {
        match &mut self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => {
                domain.capture_window_dmabuf(&mut frozen_frame, target)
            }
            AtomicRenderTransport::Worker(_) => {
                Err(io::Error::other("capture requires render worker admission"))
            }
        }
    }

    pub(crate) fn dispatch_capture(
        &mut self,
        job_id: RenderWorkerJobId,
        frozen_frame: FrozenNativeRenderFrame,
        dmabuf: Option<crate::native_output::screen_capture::WindowCaptureDmabuf>,
        ticket: oblivion_one::compositor::CaptureTicket,
    ) -> io::Result<u64> {
        let (controls_before, required_control_epoch) = self.take_render_controls_for_job()?;
        let capture = AtomicRenderWorkerCapture {
            job_id,
            frozen_frame,
            dmabuf,
            ticket,
            required_control_epoch,
            controls_before,
        };
        match self
            .render_worker_mut()
            .ok_or_else(|| io::Error::other("capture dispatch requires render-worker mode"))?
            .try_dispatch_capture(capture)
        {
            Ok(()) => Ok(required_control_epoch),
            Err(capture) => {
                self.pending_render_controls = capture.controls_before;
                Err(io::Error::other(
                    "render worker rejected a serialized capture command",
                ))
            }
        }
    }

    pub(crate) fn dispatch_effect_reload(
        &mut self,
        job_id: RenderWorkerJobId,
        previous_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
    ) -> io::Result<Option<u64>> {
        if !self.render_worker().is_some_and(|worker| !worker.busy()) {
            return Ok(None);
        }
        let (controls_before, required_control_epoch) = self.take_render_controls_for_job()?;
        let reload = AtomicRenderWorkerEffectReload {
            job_id,
            previous_generation,
            manifest: None,
            required_control_epoch,
            controls_before,
        };
        match self
            .render_worker_mut()
            .ok_or_else(|| io::Error::other("effect reload requires render-worker mode"))?
            .try_dispatch_effect_reload(reload)
        {
            Ok(()) => Ok(Some(required_control_epoch)),
            Err(reload) => {
                self.pending_render_controls = reload.controls_before;
                Ok(None)
            }
        }
    }

    pub(crate) fn reload_effect_registry_before_event_loop(
        &mut self,
        job_id: RenderWorkerJobId,
        previous_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        manifest_path: String,
        manifest: oblivion_one::effects::EffectManifest,
    ) -> Result<Option<super::super::render_worker::PreparedWorkerEffectReload>, String> {
        if !self.render_worker().is_some_and(|worker| !worker.busy()) {
            return Err(String::from(
                "startup effect reload requires an idle Atomic render worker",
            ));
        }
        let (controls_before, required_control_epoch) = self
            .take_render_controls_for_job()
            .map_err(|error| error.to_string())?;
        let reload = AtomicRenderWorkerEffectReload {
            job_id,
            previous_generation,
            manifest: Some((manifest_path, manifest)),
            required_control_epoch,
            controls_before,
        };
        let Some(worker) = self.render_worker_mut() else {
            self.pending_render_controls = reload.controls_before;
            return Err(String::from(
                "startup effect reload requires the Atomic render worker",
            ));
        };
        worker.reload_effects_before_event_loop(reload)
    }

    pub(crate) fn dispatch_deferred_release_fence(
        &mut self,
        job_id: RenderWorkerJobId,
    ) -> io::Result<Option<u64>> {
        if !self.render_worker().is_some_and(|worker| !worker.busy()) {
            return Ok(None);
        }
        let (controls_before, required_control_epoch) = self.take_render_controls_for_job()?;
        let request = AtomicRenderWorkerReleaseFence {
            job_id,
            required_control_epoch,
            controls_before,
        };
        match self
            .render_worker_mut()
            .ok_or_else(|| io::Error::other("release fence requires render-worker mode"))?
            .try_dispatch_release_fence(request)
        {
            Ok(()) => Ok(Some(required_control_epoch)),
            Err(request) => {
                self.pending_render_controls = request.controls_before;
                Ok(None)
            }
        }
    }
}
