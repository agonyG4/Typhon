use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn prepare_session_recovery(&self) -> io::Result<AtomicExplicitRecovery> {
        let swapchain = self.swapchain()?;
        let current = swapchain.current();
        Ok(AtomicExplicitRecovery {
            framebuffer: self.framebuffer(current)?,
            current,
            pool_generation: swapchain.pool_generation(),
        })
    }

    pub(crate) fn suspend_for_session(&mut self) -> io::Result<()> {
        self.direct_scanout_suspend()?;
        self.swapchain_mut()?.suspend_abandon_future_frames()?;
        Ok(())
    }

    pub(crate) fn complete_session_recovery(
        &mut self,
        recovery: AtomicExplicitRecovery,
    ) -> io::Result<NativeSessionRecoveryProgress> {
        let swapchain = self.swapchain()?;
        if swapchain.pool_generation() != recovery.pool_generation
            || swapchain.current() != recovery.current
            || self.framebuffer(recovery.current)? != recovery.framebuffer
        {
            return Err(io::Error::other(
                "explicit output recovery token no longer matches the active pool",
            ));
        }
        let suspended_fences_signaled = swapchain.suspended_fences_signaled()?;
        let pending_fence_signaled = swapchain.pending_fence_signaled()?;
        if !suspended_fences_signaled || !pending_fence_signaled {
            return Ok(NativeSessionRecoveryProgress::WaitingForSuspendedFence);
        }
        while let Some(frame) = self.swapchain_mut()?.take_suspended_frame() {
            let _ = self.queue_render_control(AtomicRenderControl::DiscardRendered {
                frame: frame.scene_commit,
            });
            drop(frame.surface_damage);
        }
        self.swapchain_mut()?.recover_suspended_slot(true)?;
        if let Some(frame) = self.swapchain_mut()?.retire_pending_after_recovery() {
            let _ = self.queue_render_control(AtomicRenderControl::DiscardRendered {
                frame: frame.scene_commit,
            });
            drop(frame.surface_damage);
        }
        match self.direct.complete_suspended() {
            DirectReleaseOutcome::Released {
                presented,
                suspended,
            } => {
                drop(presented);
                drop(suspended);
                Ok(NativeSessionRecoveryProgress::Complete)
            }
            DirectReleaseOutcome::Deferred { reason } => Err(io::Error::other(format!(
                "direct ownership release remained deferred after recovery: {reason:?}"
            ))),
            DirectReleaseOutcome::Violation { reason } => Err(io::Error::other(format!(
                "direct ownership release violated after recovery: {reason:?}"
            ))),
        }
    }

    pub(crate) fn release_direct_for_target_destroyed(&mut self) -> io::Result<()> {
        self.release_direct_with_proof(DirectReleaseProof::TargetDestroyed)
    }

    pub(crate) fn release_direct_after_synchronous_modeset(&mut self) -> io::Result<()> {
        self.release_direct_with_proof(DirectReleaseProof::SynchronousModeset)
    }

    pub(crate) fn can_retire_direct_after_synchronous_modeset(&self) -> bool {
        self.direct.ownership.submitted.is_none()
    }

    /// The caller has drained all pageflip and worker ownership and the
    /// synchronous KMS modeset has completed, so the old primary is no longer
    /// scanned out. Moving these owners out and dropping them releases each
    /// client buffer obligation exactly once.
    pub(crate) fn retire_direct_after_synchronous_modeset(&mut self) {
        debug_assert!(self.direct.ownership.submitted.is_none());
        if let DirectReleaseOutcome::Released {
            presented,
            suspended,
        } = self
            .direct
            .ownership
            .request_direct_release(DirectReleaseProof::SynchronousModeset, false)
        {
            drop(presented);
            drop(suspended);
        }
    }

    fn release_direct_with_proof(&mut self, proof: DirectReleaseProof) -> io::Result<()> {
        match self.direct.request_direct_release(proof, false) {
            DirectReleaseOutcome::Released {
                presented,
                suspended,
            } => {
                drop(presented);
                drop(suspended);
                Ok(())
            }
            DirectReleaseOutcome::Deferred { reason } => Err(io::Error::other(format!(
                "direct target-destroyed release remained deferred: {reason:?}"
            ))),
            DirectReleaseOutcome::Violation { reason } => Err(io::Error::other(format!(
                "direct target-destroyed release violated ownership: {reason:?}"
            ))),
        }
    }

    pub(crate) fn retain_direct_for_unproven_teardown(&mut self) {
        let _ = self
            .direct
            .request_direct_release(DirectReleaseProof::Unproven, false);
    }
}
