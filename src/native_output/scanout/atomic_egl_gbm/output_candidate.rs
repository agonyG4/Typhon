use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn start_worker_output_configuration_candidate(
        &mut self,
        kms: &fs::File,
        discovery: AtomicDiscovery,
        width: u32,
        height: u32,
        output_epoch: oblivion_one::native::OutputEpochId,
        pool_generation: u64,
        color_depth: OutputColorDepth,
        job_id: RenderWorkerJobId,
        frame_id: u64,
        frozen_frame: FrozenNativeRenderFrame,
        material_generation: oblivion_one::effects::EffectRegistryGeneration,
        effect_generation: oblivion_one::effects::EffectRegistryGeneration,
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) -> io::Result<AtomicOutputConfigurationCandidate> {
        if !matches!(&self.render_transport, AtomicRenderTransport::Worker(_)) {
            return Err(io::Error::other(
                "asynchronous output candidate requires the active Atomic render worker",
            ));
        }
        if self.render_worker_busy() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "render worker is busy before output candidate preparation",
            ));
        }

        let physical_fd =
            duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?;
        let drm_rdev = kms.metadata()?.rdev();
        let physical_device = gbm::Device::new(physical_fd)?;
        let mut probe = DeviceAllocationProbe {
            device: &physical_device,
            width,
            height,
        };
        let format_modifier = select_output_format_modifier_for_presentation(
            oblivion_one::compositor::OutputPresentationMode::Vsync,
            &discovery.plane_scanout_formats,
            Some(&discovery.plane_async_scanout_formats),
            &self.renderable_dmabuf_formats,
            &mut probe,
            color_depth,
        )?;
        let physical_pool = create_physical_output_pool(
            &physical_device,
            kms.as_fd(),
            width,
            height,
            format_modifier,
            pool_generation,
        )?;
        let slot = OutputSlotId::new(0).expect("slot zero is valid");
        let descriptors = match physical_pool.export_render_slot_descriptors() {
            Ok(descriptors) => descriptors,
            Err(error) => {
                physical_pool.teardown(physical_device.as_fd(), true);
                return Err(error);
            }
        };
        let render_device_fd = match duplicate_fd_cloexec(kms.as_raw_fd()) {
            Ok(fd) => fd,
            Err(error) => {
                physical_pool.teardown(physical_device.as_fd(), true);
                return Err(io::Error::from_raw_os_error(error));
            }
        };
        let target = match physical_pool.render_target_request(slot, 0) {
            Ok(target) => target,
            Err(error) => {
                physical_pool.teardown(physical_device.as_fd(), true);
                return Err(error);
            }
        };
        let identity =
            AtomicRenderCandidateIdentity::new(job_id, output_epoch, pool_generation, slot);
        let (controls_before, required_control_epoch) = match self.take_render_controls_for_job() {
            Ok(controls) => controls,
            Err(error) => {
                physical_pool.teardown(physical_device.as_fd(), true);
                return Err(error);
            }
        };
        let job = AtomicRenderCandidateJob {
            identity,
            render_device_fd,
            width,
            height,
            format_modifier,
            physical_slot_identities: physical_pool.identities(),
            descriptors,
            target,
            frame_id,
            frozen_frame,
            material_generation,
            effect_generation,
            cursor_image,
            required_control_epoch,
            controls_before,
        };
        let Some(worker) = self.render_worker_mut() else {
            physical_pool.teardown(physical_device.as_fd(), true);
            return Err(io::Error::other(
                "render worker disappeared during candidate setup",
            ));
        };
        if let Err(job) = worker.try_prepare_candidate(job) {
            self.pending_render_controls = job.controls_before;
            physical_pool.teardown(physical_device.as_fd(), true);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "render worker rejected output candidate preparation",
            ));
        }

        Ok(AtomicOutputConfigurationCandidate {
            identity,
            physical_device: Some(physical_device),
            physical_pool: Some(physical_pool),
            discovery: Some(discovery),
            render_domain_may_own: true,
            drm_rdev,
            format_modifier,
            width,
            height,
        })
    }

    pub(crate) fn try_promote_worker_output_candidate(
        &mut self,
        identity: AtomicRenderCandidateIdentity,
    ) -> io::Result<bool> {
        if self.render_worker_busy() {
            return Ok(false);
        }
        let (controls_before, required_control_epoch) = self.take_render_controls_for_job()?;
        let Some(worker) = self.render_worker_mut() else {
            self.pending_render_controls = controls_before;
            return Err(io::Error::other(
                "render worker disappeared before candidate promotion",
            ));
        };
        match worker.try_promote_candidate(identity, controls_before, required_control_epoch) {
            Ok(()) => Ok(true),
            Err((error, controls_before)) => {
                self.pending_render_controls = controls_before;
                if error.kind() == io::ErrorKind::WouldBlock {
                    Ok(false)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub(crate) fn try_discard_worker_output_candidate(
        &mut self,
        identity: AtomicRenderCandidateIdentity,
    ) -> io::Result<bool> {
        if self.render_worker_busy() {
            return Ok(false);
        }
        let Some(worker) = self.render_worker_mut() else {
            return Err(io::Error::other(
                "render worker disappeared before candidate discard",
            ));
        };
        match worker.try_discard_candidate(identity) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn adopt_worker_output_candidate(
        &mut self,
        mut candidate: AtomicOutputConfigurationCandidate,
        frame: Box<AtomicRenderedFrameParts>,
        render_info: AtomicRenderDomainInfo,
    ) -> io::Result<()> {
        if !matches!(&self.render_transport, AtomicRenderTransport::Worker(_)) {
            return Err(io::Error::other(
                "cannot adopt a worker output candidate without worker ownership",
            ));
        }
        if candidate.identity.pool_generation != candidate.pool_generation() {
            return Err(io::Error::other(
                "candidate physical pool generation mismatch",
            ));
        }
        let (physical_device, physical_pool, discovery, drm_rdev, format_modifier, width, height) =
            candidate.take_parts()?;
        let ten_bit_output_capable = ten_bit_output_capable(
            &discovery,
            render_info.dmabuf_feedback.formats(),
            &mut DeviceAllocationProbe {
                device: &physical_device,
                width,
                height,
            },
        );
        let physical_identities = physical_pool.identities();
        if physical_pool.pool_generation() != candidate.identity.pool_generation
            || !physical_identities
                .contains(&(candidate.identity.slot, candidate.identity.pool_generation))
            || physical_identities
                .iter()
                .any(|(_, generation)| *generation != candidate.identity.pool_generation)
        {
            std::mem::forget(physical_pool);
            std::mem::forget(physical_device);
            return Err(io::Error::other(
                "candidate physical pool does not match its render identity",
            ));
        }
        let scanout_capabilities = discover_direct_scanout_capabilities(
            &discovery.plane_scanout_formats,
            &render_info.dmabuf_feedback,
        );
        let scanout_capabilities = DirectScanoutFeedbackCapabilities::new(
            drm_rdev,
            candidate.identity.pool_generation,
            discovery.pipeline.plane.get(),
            scanout_capabilities,
        );
        let kms_presentable_client_formats = discover_kms_presentable_client_formats(
            &discovery.plane_scanout_formats,
            render_info.dmabuf_feedback.formats(),
        );
        let kms_preferred_selection = resolve_kms_preferred_dmabuf_policy(
            KmsPreferredDmabufPolicy::from_env(),
            &render_info.egl_vendor,
            render_info.dmabuf_feedback.formats(),
            &kms_presentable_client_formats,
        );
        self.dmabuf_kms_preferred_state = kms_preferred_selection.summary();
        self.dmabuf_feedback = EglGlesDmabufFeedback::with_scanout_tranche(
            scanout_capabilities.formats.iter().map(|format| {
                EglGlesDmabufFormat::new(
                    DrmFormat::from_fourcc(format.format),
                    DrmModifier(format.modifier),
                )
            }),
            kms_preferred_selection.advertised_renderer_formats,
        );
        self.dmabuf_scanout_capabilities = scanout_capabilities;
        self.dmabuf_main_device = render_info.dmabuf_main_device;
        self.dmabuf_main_device_path = render_info.dmabuf_main_device_path;
        self.dmabuf_egl_vendor = render_info.egl_vendor;
        self.lifecycle_animation_available = render_info.lifecycle_animation_available;
        self.squash_animation_available = render_info.squash_animation_available;
        self.renderable_dmabuf_formats = render_info.dmabuf_feedback.formats().to_vec();
        self.async_page_flip_capable = discovery.optional.async_page_flip;
        self.async_format_capable = discovery
            .plane_async_scanout_formats
            .contains(&format_modifier);
        self.vrr_connector_capable = discovery.pipeline.connector_props.vrr_capable.is_some()
            && discovery
                .pipeline
                .connector_props
                .vrr_capable_value
                .is_some_and(|value| value != 0);
        self.vrr_crtc_property_available = discovery.pipeline.crtc_props.vrr_enabled.is_some();
        self.connector_content_types = [
            DrmContentType::Graphics,
            DrmContentType::Photo,
            DrmContentType::Cinema,
            DrmContentType::Game,
        ]
        .into_iter()
        .filter(|content_type| {
            discovery
                .pipeline
                .connector_props
                .content_type_value(content_type.as_str())
                .is_some()
        })
        .collect();
        self.async_crtc_id = discovery.pipeline.crtc.get();
        self.async_primary_plane_id = discovery.pipeline.plane.get();
        let output_epoch = candidate.identity.output_epoch;
        self.async_output_generation = output_epoch.get();

        let output_id = self.direct.output_id;
        let old_pool = self.physical_pool.replace(physical_pool);
        let old_device = self._physical_device.replace(physical_device);
        self.direct = DirectScanoutControl::new(
            self._physical_device
                .as_ref()
                .expect("candidate physical device installed")
                .as_fd(),
            self.direct.drm_session_generation,
            output_epoch,
            output_id,
        );
        self.width = width;
        self.height = height;
        self.format_modifier = format_modifier;
        self.ten_bit_output_capable = ten_bit_output_capable;
        self.render_slot_identities = self
            .physical_pool
            .as_ref()
            .expect("candidate physical pool installed")
            .identities();
        self.swapchain = None;
        if let (Some(pool), Some(device)) = (old_pool, old_device.as_ref()) {
            pool.teardown(device.as_fd(), self.drm_cleanup_armed);
        }
        drop(old_device);
        self.promote_initial_presented(frame.slot, frame.scene_commit)
    }
}
