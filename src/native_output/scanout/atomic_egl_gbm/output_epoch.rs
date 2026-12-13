use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn refresh_vrr_capability(
        &mut self,
        vrr_connector_capable: bool,
        vrr_crtc_property_available: bool,
    ) {
        self.vrr_connector_capable = vrr_connector_capable;
        self.vrr_crtc_property_available = vrr_crtc_property_available;
    }

    /// Persistent pageflip qualification, independent of per-frame TEST_ONLY.
    pub(crate) fn vrr_generation_rejected(&self, generation: u64) -> bool {
        self.variable_pageflip_qualification
            .rejects_mode(OutputPresentationMode::AdaptiveSync, generation)
    }

    pub(crate) fn vrr_cadence_unstable(&self) -> bool {
        self.vrr_cadence_unstable
    }

    pub(crate) fn set_vrr_cadence_unstable(&mut self, unstable: bool) {
        self.vrr_cadence_unstable = unstable;
    }

    pub(crate) fn rebind_output_epoch(
        &mut self,
        output_epoch: crate::native_output::OutputEpochId,
        drm_session_generation: crate::native_output::output::DrmSessionGeneration,
        vrr_connector_capable: bool,
        vrr_crtc_property_available: bool,
    ) -> io::Result<()> {
        self.vrr_connector_capable = vrr_connector_capable;
        self.vrr_crtc_property_available = vrr_crtc_property_available;
        if self.direct.drm_session_generation != drm_session_generation {
            self.cursor_gpu_pool = None;
        }
        let Some(pool) = self.physical_pool.as_ref() else {
            self.bind_output_epoch(output_epoch);
            self.direct
                .framebuffer_cache
                .rebind_session_generation(drm_session_generation);
            self.direct.drm_session_generation = drm_session_generation;
            return Ok(());
        };
        validate_split_slot_pairing(
            &pool.identities(),
            &self.render_slot_identities,
            pool.pool_generation(),
        )
        .expect("session recovery starts with exactly paired Atomic pools");
        let pool_generation = self.swapchain().and_then(|swapchain| {
            swapchain
                .pool_generation()
                .checked_add(1)
                .filter(|generation| *generation != 0)
                .ok_or_else(|| io::Error::other("output pool generation exhausted"))
        })?;
        if let Some(swapchain) = self.swapchain.as_mut() {
            swapchain
                .rebind_pool_generation(pool_generation)
                .expect("recovery retires all non-current explicit output ownership");
        }
        self.physical_pool
            .as_mut()
            .expect("physical pool was checked above")
            .rebind_pool_generation(pool_generation);
        self.queue_render_control(AtomicRenderControl::RebindPoolGeneration(pool_generation))?;
        self.render_slot_identities = self
            .render_slot_identities
            .iter()
            .map(|(id, _)| (*id, pool_generation))
            .collect();
        validate_split_slot_pairing(
            &self
                .physical_pool
                .as_ref()
                .expect("physical pool remains installed during recovery")
                .identities(),
            &self.render_slot_identities,
            pool_generation,
        )
        .expect("session recovery rebinds physical and render pools together");
        self.bind_output_epoch(output_epoch);
        self.direct
            .framebuffer_cache
            .rebind_session_generation(drm_session_generation);
        self.direct.drm_session_generation = drm_session_generation;
        self.queue_render_control(AtomicRenderControl::InvalidatePresentedDamageHistory)?;
        if matches!(&self.render_transport, AtomicRenderTransport::Worker(_)) {
            let (controls, required_epoch) = self.take_render_controls_for_job()?;
            let applied_epoch = self
                .render_worker_mut()
                .ok_or_else(|| io::Error::other("render worker disappeared during session rebind"))?
                .apply_controls_while_quiesced(controls, required_epoch)?;
            if applied_epoch != required_epoch {
                return Err(io::Error::other(
                    "render worker acknowledged a stale session rebind control epoch",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn bind_output_epoch(&mut self, output_epoch: crate::native_output::OutputEpochId) {
        let generation = output_epoch.get();
        self.direct.output_epoch = output_epoch;
        self.direct.inhibit_until_composited_present = true;
        self.direct.identity_viewport_metadata_logged = false;
        self.direct.last_debug_candidate = None;
        self.direct.allocation_stability = Default::default();
        self.dmabuf_scanout_capabilities.output_generation = generation;
        self.async_output_generation = generation;
        self.presentation_validation_accepted.clear();
        self.presentation_validation_rejected.clear();
        self.variable_pageflip_qualification.clear();
        self.fence_tail = Default::default();
        self.last_ready_deadline_hint = None;
    }

    pub(crate) fn physical_pool_generation(&self) -> Option<u64> {
        self.physical_pool
            .as_ref()
            .map(AtomicPhysicalOutputPool::pool_generation)
    }

    pub(crate) fn current_compositor_framebuffer_for_same_storage_modeset(
        &self,
        expected_width: u32,
        expected_height: u32,
    ) -> io::Result<ReusableAtomicCompositorFramebufferLookup> {
        let availability =
            reusable_storage_availability(self.physical_pool.is_some(), self.swapchain.is_some())?;
        match availability {
            ReusableStorageAvailability::Unavailable(reason) => {
                return Ok(ReusableAtomicCompositorFramebufferLookup::Unavailable(
                    reason,
                ));
            }
            ReusableStorageAvailability::Available => {}
        }
        let (Some(pool), Some(swapchain)) = (&self.physical_pool, &self.swapchain) else {
            unreachable!("available reusable storage requires both active pool and swapchain")
        };
        let pool_generation = pool.pool_generation();
        if self.width != expected_width || self.height != expected_height {
            return Err(io::Error::other(
                "active Atomic scanout dimensions disagree with the authoritative output",
            ));
        }
        if pool
            .slots()
            .iter()
            .any(|slot| slot.bo.width() != self.width || slot.bo.height() != self.height)
        {
            return Err(io::Error::other(
                "active Atomic physical pool dimensions disagree with the scanout",
            ));
        }
        let current_slot = swapchain.current();
        if !swapchain.contains_slot(current_slot) {
            return Err(io::Error::other(
                "active Atomic swapchain current slot is outside its slot set",
            ));
        }
        let physical_slot = pool.physical_slot(current_slot)?;
        let framebuffer_sidecar = swapchain.current_framebuffer_id();
        prove_reusable_compositor_framebuffer(
            &pool.identities(),
            &self.render_slot_identities,
            pool_generation,
            swapchain.pool_generation(),
            current_slot,
            swapchain.contains_slot(current_slot),
            physical_slot.framebuffer,
            framebuffer_sidecar,
            self.width,
            self.height,
        )
        .map(ReusableAtomicCompositorFramebufferLookup::Proven)
    }

    pub(crate) fn gpu_residency_domain_snapshot(
        &self,
    ) -> crate::gpu_residency::GpuResidencyDomainSnapshot {
        let Some(pool) = self.physical_pool.as_ref() else {
            return crate::gpu_residency::GpuResidencyDomainSnapshot::new(
                crate::gpu_residency::GpuResidencyOwner::NativeOutput,
                crate::gpu_residency::ResourceDomain::OutputScanout,
                crate::gpu_residency::ResourceOwnership::CompositorOwned,
                crate::gpu_residency::ResourceCoverage::Uninstrumented,
            );
        };
        let generation = pool.pool_generation();
        let (states, coverage) = match self.swapchain.as_ref() {
            Some(swapchain) if swapchain.pool_generation() == generation => (
                std::array::from_fn(|index| swapchain.residency_protection(pool.slots()[index].id)),
                crate::gpu_residency::ResourceCoverage::Instrumented,
            ),
            _ => (
                [crate::gpu_residency::OutputSlotProtection::Unknown; 3],
                crate::gpu_residency::ResourceCoverage::PartiallyInstrumented,
            ),
        };
        let mut summary = crate::gpu_residency::output_pool_domain_snapshot(
            generation,
            self.width,
            self.height,
            states,
        );
        summary.coverage = coverage;
        summary
    }

    pub(crate) fn direct_import_cache_diagnostics(
        &self,
    ) -> crate::gpu_residency::DirectImportCacheDiagnostics {
        self.direct.framebuffer_cache.diagnostics()
    }

    pub(crate) fn next_pool_generation(&self) -> io::Result<u64> {
        self.swapchain()?
            .pool_generation()
            .checked_add(1)
            .filter(|generation| *generation != 0)
            .ok_or_else(|| io::Error::other("output pool generation exhausted"))
    }
}
