use super::*;

pub(super) struct DeviceAllocationProbe<'a> {
    pub(super) device: &'a gbm::Device<std::os::fd::OwnedFd>,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) fn discover_direct_scanout_capabilities(
    plane_formats: &[DrmFormatModifierPair],
    renderer_dmabuf_feedback: &EglGlesDmabufFeedback,
) -> Vec<DirectScanoutFormatCapability> {
    plane_formats
        .iter()
        .copied()
        .filter_map(|format| {
            let drm_format = DrmFormat::from_fourcc(format.fourcc);
            if !drm_format.is_opaque_packed_rgb_scanout() || format.modifier == DrmModifier::INVALID.0 {
                return None;
            }
            let modifier = DrmModifier(format.modifier);
            if !renderer_dmabuf_feedback.supports(drm_format, modifier) {
                return None;
            }
            Some(DirectScanoutFormatCapability {
                format: format.fourcc,
                modifier: format.modifier,
            })
        })
        .collect()
}

/// Whether a 10-bit request would actually get a 2:10:10:10 swapchain rather
/// than the 8-bit fallback.
pub(super) fn ten_bit_output_capable(
    discovery: &AtomicDiscovery,
    renderable: &[EglGlesDmabufFormat],
    probe: &mut impl GbmAllocationProbe,
) -> bool {
    select_output_format_modifier_for_presentation(
        oblivion_one::compositor::OutputPresentationMode::Vsync,
        &discovery.plane_scanout_formats,
        Some(&discovery.plane_async_scanout_formats),
        renderable,
        probe,
        OutputColorDepth::Bits10,
    )
    .is_ok_and(|selected| output_format_color_depth(selected.fourcc) == OutputColorDepth::Bits10)
}

impl GbmAllocationProbe for DeviceAllocationProbe<'_> {
    fn supports(&mut self, candidate: DrmFormatModifierPair) -> bool {
        let Ok(format) = gbm::Format::try_from(candidate.fourcc) else {
            return false;
        };
        self.device
            .create_buffer_object_with_modifiers2::<()>(
                self.width,
                self.height,
                format,
                iter::once(gbm::Modifier::from(candidate.modifier)),
                gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING,
            )
            .is_ok()
    }
}

pub(super) fn create_physical_output_pool(
    device: &gbm::Device<std::os::fd::OwnedFd>,
    drm: BorrowedFd<'_>,
    width: u32,
    height: u32,
    format_modifier: DrmFormatModifierPair,
    pool_generation: u64,
) -> io::Result<AtomicPhysicalOutputPool> {
    let format = gbm::Format::try_from(format_modifier.fourcc)
        .map_err(|_| io::Error::other("selected output FourCC is unsupported by GBM"))?;
    let usage = gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING;
    let mut physical_slots = Vec::with_capacity(EXPLICIT_OUTPUT_SLOT_CAPACITY);

    for raw_id in 0..EXPLICIT_OUTPUT_SLOT_CAPACITY {
        let mut framebuffer_created = None;
        let slot = (|| {
            let bo = device.create_buffer_object_with_modifiers2::<()>(
                width,
                height,
                format,
                iter::once(gbm::Modifier::from(format_modifier.modifier)),
                usage,
            )?;
            let descriptor = explicit_framebuffer_descriptor(&bo)?;
            let framebuffer = add_explicit_framebuffer(drm, &descriptor)?;
            crate::gpu_residency::record_gpu_resource_allocation(
                crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
                None,
            );
            framebuffer_created = Some(framebuffer);
            let id = OutputSlotId::new(u8::try_from(raw_id).unwrap()).unwrap();
            let physical = AtomicOutputSlotBacking::new(id, pool_generation, bo, framebuffer);
            Ok(physical)
        })();

        match slot {
            Ok(physical) => physical_slots.push(physical),
            Err(error) => {
                if let Some(framebuffer) = framebuffer_created {
                    super::super::output_slot::remove_explicit_framebuffer(drm, framebuffer);
                }
                AtomicPhysicalOutputPool::remove_framebuffers(&physical_slots, drm);
                drop(physical_slots);
                return Err(error);
            }
        }
    }

    if let Err(error) = AtomicPhysicalOutputPool::validate_slots(&physical_slots, pool_generation) {
        AtomicPhysicalOutputPool::remove_framebuffers(&physical_slots, drm);
        drop(physical_slots);
        return Err(error);
    }
    let physical_slots: [AtomicOutputSlotBacking; EXPLICIT_OUTPUT_SLOT_CAPACITY] =
        match physical_slots.try_into() {
            Ok(slots) => slots,
            Err(slots) => {
                AtomicPhysicalOutputPool::remove_framebuffers(&slots, drm);
                drop(slots);
                return Err(io::Error::other(
                    "explicit physical output pool did not construct 3 slots",
                ));
            }
        };
    Ok(AtomicPhysicalOutputPool::from_validated_slots(
        physical_slots,
        pool_generation,
    ))
}

fn create_physical_pool_with_render_import(
    device: &gbm::Device<std::os::fd::OwnedFd>,
    drm: BorrowedFd<'_>,
    width: u32,
    height: u32,
    format_modifier: DrmFormatModifierPair,
    pool_generation: u64,
    import: impl FnOnce(Vec<AtomicRenderSlotDescriptor>, &[(OutputSlotId, u64)]) -> io::Result<()>,
) -> io::Result<AtomicPhysicalOutputPool> {
    let mut physical_pool = Some(create_physical_output_pool(
        device,
        drm,
        width,
        height,
        format_modifier,
        pool_generation,
    )?);
    let physical_identities = physical_pool
        .as_ref()
        .expect("new physical pool remains owned during render import")
        .identities();
    let descriptors = match physical_pool
        .as_ref()
        .expect("new physical pool remains owned during descriptor export")
        .export_render_slot_descriptors()
    {
        Ok(descriptors) => descriptors,
        Err(error) => {
            if let Some(pool) = physical_pool.take() {
                pool.teardown(drm, true);
            }
            return Err(error);
        }
    };
    if let Err(error) = import(descriptors, &physical_identities) {
        if let Some(pool) = physical_pool.take() {
            if error.kind() == io::ErrorKind::TimedOut {
                // The worker may still own imported images and the same DRM
                // file. A timeout is not proof of quiescence. Never remove
                // framebuffer IDs or free BOs on an unconfirmed shutdown.
                eprintln!("native render bootstrap: retaining unconfirmed physical pool until process exit");
                std::mem::forget(pool);
            } else {
                pool.teardown(drm, true);
            }
        }
        return Err(error);
    }
    Ok(physical_pool.expect("successful import retains physical pool"))
}

pub(super) fn create_synchronous_render_setup(
    kms: &fs::File,
    discovery: &AtomicDiscovery,
    physical_device: &gbm::Device<std::os::fd::OwnedFd>,
    width: u32,
    height: u32,
    pool_generation: u64,
    color_depth: OutputColorDepth,
    allow_experimental_yuv: bool,
) -> io::Result<(
    AtomicRenderTransport,
    DrmFormatModifierPair,
    super::super::atomic_render_domain::AtomicRenderDomainInfo,
    AtomicPhysicalOutputPool,
)> {
    let render_fd = duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?;
    let render_device = gbm::Device::new(render_fd)?;
    let bootstrap = AtomicRenderDomainBootstrap::new(render_device)?;
    let mut probe = DeviceAllocationProbe {
        device: physical_device,
        width,
        height,
    };
    let format_modifier = select_output_format_modifier_for_presentation(
        oblivion_one::compositor::OutputPresentationMode::Vsync,
        &discovery.plane_scanout_formats,
        Some(&discovery.plane_async_scanout_formats),
        bootstrap.renderable_dmabuf_formats(),
        &mut probe,
        color_depth,
    )?;
    let (mut domain, info) = bootstrap.initialize_renderer_with_yuv_policy(
        width, height, format_modifier, allow_experimental_yuv,
    )?;
    let pool = create_physical_pool_with_render_import(
        physical_device,
        kms.as_fd(),
        width,
        height,
        format_modifier,
        pool_generation,
        |descriptors, identities| {
            match domain.install_pool(descriptors, pool_generation, identities) {
                Ok(()) => Ok(()),
                Err(error) if domain.teardown() => Err(error),
                Err(error) => Err(io::Error::new(io::ErrorKind::TimedOut, format!(
                    "synchronous render pool import failed: {error}; retirement unconfirmed"
                ))),
            }
        },
    )?;
    Ok((
        AtomicRenderTransport::Synchronous(domain),
        format_modifier,
        info,
        pool,
    ))
}

pub(super) fn create_worker_render_setup(
    kms: &fs::File,
    discovery: &AtomicDiscovery,
    physical_device: &gbm::Device<std::os::fd::OwnedFd>,
    width: u32,
    height: u32,
    pool_generation: u64,
    color_depth: OutputColorDepth,
    initial_generation: std::sync::Arc<oblivion_one::effects::EffectRegistryGeneration>,
    cursor_image: std::sync::Arc<oblivion_one::cursor_theme::CompositorCursorImage>,
) -> io::Result<(
    AtomicRenderTransport,
    DrmFormatModifierPair,
    super::super::atomic_render_domain::AtomicRenderDomainInfo,
    AtomicPhysicalOutputPool,
)> {
    let render_device_fd =
        duplicate_fd_cloexec(kms.as_raw_fd()).map_err(io::Error::from_raw_os_error)?;
    let (mut worker, renderable_formats) = AtomicRenderWorkerHandle::start(render_device_fd)?;
    let mut probe = DeviceAllocationProbe {
        device: physical_device,
        width,
        height,
    };
    let format_modifier = select_output_format_modifier_for_presentation(
        oblivion_one::compositor::OutputPresentationMode::Vsync,
        &discovery.plane_scanout_formats,
        Some(&discovery.plane_async_scanout_formats),
        &renderable_formats,
        &mut probe,
        color_depth,
    )?;
    let mut render_info = None;
    let pool = create_physical_pool_with_render_import(
        physical_device,
        kms.as_fd(),
        width,
        height,
        format_modifier,
        pool_generation,
        |descriptors, identities| {
            match worker.initialize(
                width,
                height,
                pool_generation,
                format_modifier,
                descriptors,
                identities.to_vec(),
                std::sync::Arc::clone(&initial_generation),
                std::sync::Arc::clone(&initial_generation),
                std::sync::Arc::clone(&cursor_image),
            ) {
                Ok(info) => {
                    render_info = Some(info);
                    Ok(())
                }
                Err(error) => match worker.shutdown_and_join() {
                    Ok(()) => Err(io::Error::other(format!(
                        "render worker initialization failed; shutdown confirmed: {error}"
                    ))),
                    Err(shutdown_error) => Err(io::Error::new(io::ErrorKind::TimedOut, format!(
                        "render worker initialization failed: {error}; shutdown unconfirmed: {shutdown_error}"
                    ))),
                },
            }
        },
    )?;
    let render_info = render_info.expect("successful worker import returns renderer info");
    Ok((
        AtomicRenderTransport::Worker(worker),
        format_modifier,
        render_info,
        pool,
    ))
}
