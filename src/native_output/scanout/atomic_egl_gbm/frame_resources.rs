use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn stage_gpu_screencopy(
        &mut self,
        target: crate::native_output::gpu_screencopy::GpuScreencopyTarget,
    ) {
        self.staged_screencopy_targets.push(target);
    }

    pub(crate) fn has_staged_gpu_screencopy(&self) -> bool {
        !self.staged_screencopy_targets.is_empty()
    }

    /// Fail every staged target that has not reached a render job.
    pub(crate) fn clear_staged_gpu_screencopy(&mut self) {
        self.staged_screencopy_targets.clear();
    }

    /// Targets of a frame that came back without a composited slot are
    /// retried on the next frame a bounded number of times.
    pub(super) fn reclaim_screencopy_targets(
        &mut self,
        frozen_frame: &mut FrozenNativeRenderFrame,
    ) {
        for mut target in frozen_frame.screencopy_targets.drain(..) {
            if target.retry_after_unrendered_frame() {
                self.staged_screencopy_targets.push(target);
            }
        }
    }

    pub(crate) fn create_render_fence(&self) -> io::Result<NativeRenderFence> {
        match &self.render_transport {
            AtomicRenderTransport::Synchronous(domain) => domain.create_render_fence(),
            AtomicRenderTransport::Worker(_) => Err(io::Error::other(
                "render fence creation must run as a render-worker command",
            )),
        }
    }

    pub(crate) fn duplicate_ready_render_completion_fd(&self) -> io::Result<std::os::fd::OwnedFd> {
        self.swapchain()?.duplicate_ready_render_completion_fd()
    }

    pub(crate) fn initial_slot(&self) -> OutputSlotId {
        OutputSlotId::new(0).expect("slot zero is valid")
    }

    pub(crate) const fn output_color_depth(&self) -> OutputColorDepth {
        output_format_color_depth(self.format_modifier.fourcc)
    }

    pub(crate) const fn ten_bit_output_capable(&self) -> bool {
        self.ten_bit_output_capable
    }

    pub(crate) const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub(crate) fn framebuffer(&self, slot: OutputSlotId) -> io::Result<FramebufferId> {
        Ok(self.physical_slot(slot)?.framebuffer)
    }

    /// Abandon an unpresented render after the caller has proven completion of
    /// all GLES work for this context. The slot's recorded presentation age is
    /// invalidated before its rendering ownership is released.
    pub(super) fn complete_unpresented_render(&mut self, slot: OutputSlotId) -> io::Result<()> {
        if self.swapchain()?.rendering_slot() != Some(slot) {
            return Err(io::Error::other(
                "completed unpresented output slot does not match active rendering ownership",
            ));
        }
        self.physical_slot_mut(slot)?
            .invalidate_after_unpresented_render();
        self.swapchain_mut()?.complete_unpresented_render(slot)
    }

    pub(crate) fn plane_count(&self) -> io::Result<u32> {
        self.physical_pool
            .as_ref()
            .ok_or_else(|| io::Error::other("explicit output pool is unavailable"))?
            .plane_count()
    }
}
