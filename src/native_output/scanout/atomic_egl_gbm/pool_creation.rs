use super::*;

impl AtomicEglGbmScanout {
    pub(crate) fn create_unattached_pool(
        kms: &fs::File,
        discovery: &AtomicDiscovery,
        width: u32,
        height: u32,
        output_epoch: crate::native_output::OutputEpochId,
        drm_session_generation: crate::native_output::output::DrmSessionGeneration,
        pool_generation: u64,
        output_id: OutputId,
        color_depth: OutputColorDepth,
        initial_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) -> io::Result<Self> {
        let worker_policy = AtomicRenderWorkerPolicy::parse(
            std::env::var("OBLIVION_ONE_RENDER_WORKER").ok().as_deref(),
        )
        .map_err(io::Error::other)?;
        Self::create_unattached_pool_with_policy(
            kms,
            discovery,
            width,
            height,
            output_epoch,
            drm_session_generation,
            pool_generation,
            output_id,
            worker_policy,
            color_depth,
            initial_generation,
            cursor_image,
        )
    }

    /// Output reconfiguration on an already synchronous transport must stay
    /// synchronous; it must not create a render worker from the event loop.
    pub(crate) fn create_synchronous_unattached_pool(
        kms: &fs::File,
        discovery: &AtomicDiscovery,
        width: u32,
        height: u32,
        output_epoch: crate::native_output::OutputEpochId,
        drm_session_generation: crate::native_output::output::DrmSessionGeneration,
        pool_generation: u64,
        output_id: OutputId,
        color_depth: OutputColorDepth,
        initial_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) -> io::Result<Self> {
        Self::create_unattached_pool_with_policy(
            kms,
            discovery,
            width,
            height,
            output_epoch,
            drm_session_generation,
            pool_generation,
            output_id,
            AtomicRenderWorkerPolicy::Off,
            color_depth,
            initial_generation,
            cursor_image,
        )
    }

    fn create_unattached_pool_with_policy(
        kms: &fs::File,
        discovery: &AtomicDiscovery,
        width: u32,
        height: u32,
        output_epoch: crate::native_output::OutputEpochId,
        drm_session_generation: crate::native_output::output::DrmSessionGeneration,
        pool_generation: u64,
        output_id: OutputId,
        worker_policy: AtomicRenderWorkerPolicy,
        color_depth: OutputColorDepth,
        initial_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
        cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
    ) -> io::Result<Self> {
        let physical_fd =
            duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?;
        let physical_device = gbm::Device::new(physical_fd)?;
        let setup = (|| -> io::Result<_> {
            Ok(match worker_policy {
                AtomicRenderWorkerPolicy::Off => create_synchronous_render_setup(
                    kms,
                    discovery,
                    &physical_device,
                    width,
                    height,
                    pool_generation,
                    color_depth,
                    true,
                )
                .map(|setup| {
                    (
                        setup.0,
                        setup.1,
                        setup.2,
                        setup.3,
                        AtomicRenderWorkerStartup::IntentionallySynchronous,
                    )
                })?,
                AtomicRenderWorkerPolicy::Auto => {
                    match create_worker_render_setup(
                        kms,
                        discovery,
                        &physical_device,
                        width,
                        height,
                        pool_generation,
                        color_depth,
                        std::sync::Arc::clone(&initial_generation),
                        std::sync::Arc::clone(&cursor_image),
                    ) {
                        Ok(setup) => (
                            setup.0,
                            setup.1,
                            setup.2,
                            setup.3,
                            AtomicRenderWorkerStartup::WorkerStarted,
                        ),
                        Err(worker_error) if worker_error.kind() == io::ErrorKind::TimedOut => {
                            // A worker that might still own the DRM/EGL domain
                            // cannot be replaced by a synchronous peer safely.
                            return Err(worker_error);
                        }
                        Err(worker_error) => {
                            eprintln!(
                                "native render worker: requested=auto effective=synchronous startup=automatic_startup_degraded reason=worker_bootstrap_failed error={worker_error}"
                            );
                            create_synchronous_render_setup(
                                kms,
                                discovery,
                                &physical_device,
                                width,
                                height,
                                pool_generation,
                                color_depth,
                                false,
                            )
                            .map(|setup| {
                                (
                                    setup.0,
                                    setup.1,
                                    setup.2,
                                    setup.3,
                                    AtomicRenderWorkerStartup::AutomaticStartupDegraded,
                                )
                            })?
                        }
                    }
                }
                AtomicRenderWorkerPolicy::Force => {
                    let setup = create_worker_render_setup(
                        kms,
                        discovery,
                        &physical_device,
                        width,
                        height,
                        pool_generation,
                        color_depth,
                        std::sync::Arc::clone(&initial_generation),
                        std::sync::Arc::clone(&cursor_image),
                    )?;
                    (
                        setup.0,
                        setup.1,
                        setup.2,
                        setup.3,
                        AtomicRenderWorkerStartup::WorkerStarted,
                    )
                }
            })
        })();
        let (render_transport, format_modifier, render_info, physical_pool, worker_startup) =
            match setup {
                Ok(setup) => setup,
                Err(error) => {
                    if error.kind() == io::ErrorKind::TimedOut {
                        // GBM BOs retain a native device pointer, not this
                        // owning DRM fd. Retain both if pool retirement is unproven.
                        std::mem::forget(physical_device);
                    }
                    return Err(error);
                }
            };
        let transport_kind = match &render_transport {
            AtomicRenderTransport::Synchronous(_) => AtomicRenderTransportKind::Synchronous,
            AtomicRenderTransport::Worker(_) => AtomicRenderTransportKind::Worker,
        };
        let render_slot_identities = physical_pool.identities();
        println!(
            "native Atomic render transport: requested={} effective={} startup={} two_stage_bootstrap={}",
            worker_policy.as_str(),
            transport_kind.as_str(),
            worker_startup.as_str(),
            matches!(transport_kind, AtomicRenderTransportKind::Worker),
        );

        let renderable_dmabuf_formats = render_info.dmabuf_feedback.formats().to_vec();
        let ten_bit_output_capable = ten_bit_output_capable(
            discovery,
            &renderable_dmabuf_formats,
            &mut DeviceAllocationProbe {
                device: &physical_device,
                width,
                height,
            },
        );
        let scanout_capabilities = discover_direct_scanout_capabilities(
            &discovery.plane_scanout_formats,
            &render_info.dmabuf_feedback,
        );
        let scanout_capabilities = DirectScanoutFeedbackCapabilities::new(
            kms.metadata()?.rdev(),
            pool_generation,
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
        let dmabuf_kms_preferred_state = kms_preferred_selection.summary();
        let dmabuf_feedback = EglGlesDmabufFeedback::with_scanout_tranche(
            scanout_capabilities.formats.iter().map(|format| {
                EglGlesDmabufFormat::new(
                    DrmFormat::from_fourcc(format.format),
                    DrmModifier(format.modifier),
                )
            }),
            kms_preferred_selection.advertised_renderer_formats,
        );
        Ok(Self {
            _physical_device: Some(physical_device),
            physical_pool: Some(physical_pool),
            render_transport,
            pending_render_controls: Vec::new(),
            render_control_epoch: 0,
            render_control_overflowed: false,
            coalesced_render_control_revisions: 0,
            peak_pending_render_control_depth: 0,
            render_slot_identities,
            lifecycle_animation_available: render_info.lifecycle_animation_available,
            squash_animation_available: render_info.squash_animation_available,
            swapchain: None,
            cursor_gpu_pool: None,
            direct: DirectScanoutControl::new(
                kms.as_fd(),
                drm_session_generation,
                output_epoch,
                output_id,
            ),
            width,
            height,
            dmabuf_feedback,
            dmabuf_main_device: render_info.dmabuf_main_device,
            dmabuf_main_device_path: render_info.dmabuf_main_device_path,
            dmabuf_egl_vendor: render_info.egl_vendor,
            dmabuf_scanout_capabilities: scanout_capabilities,
            dmabuf_kms_preferred_state,
            format_modifier,
            ten_bit_output_capable,
            drm_cleanup_armed: true,
            renderable_dmabuf_formats,
            deadline_hints_enabled: true,
            fence_tail: Default::default(),
            last_ready_deadline_hint: None,
            counters: ExplicitOutputCounters::default(),
            async_page_flip_capable: discovery.optional.async_page_flip,
            async_format_capable: discovery
                .plane_async_scanout_formats
                .contains(&format_modifier),
            vrr_connector_capable: discovery.pipeline.connector_props.vrr_capable.is_some()
                && discovery
                    .pipeline
                    .connector_props
                    .vrr_capable_value
                    .is_some_and(|value| value != 0),
            vrr_crtc_property_available: discovery.pipeline.crtc_props.vrr_enabled.is_some(),
            vrr_cadence_unstable: true,
            connector_content_types: [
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
            .collect(),
            async_crtc_id: discovery.pipeline.crtc.get(),
            async_primary_plane_id: discovery.pipeline.plane.get(),
            async_output_generation: output_epoch.get(),
            presentation_validation_accepted: HashSet::new(),
            presentation_validation_rejected: HashSet::new(),
            variable_pageflip_qualification: VariablePageflipQualification::default(),
            presentation_decisions: Default::default(),
            staged_screencopy_targets: Vec::new(),
        })
    }
}
