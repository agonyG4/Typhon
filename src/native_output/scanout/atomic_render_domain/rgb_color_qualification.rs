//! Diagnostic only: actual native GBM render domain, no DRM master.
use super::*;
use crate::egl_renderer::{
    screencopy_blit::DmabufRenderTarget, tests::color_transform::qualify_native_rgb_source,
};
use oblivion_one::render_backend::buffer::{
    BufferSize, DmabufBufferHandle, DmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};

#[test]
#[ignore = "requires real render-node GBM/EGL interop"]
fn native_gbm_rgb_color_qualification() {
    let path = std::env::var("TYPHON_TEST_COLOR_RENDER_NODE")
        .unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let fd: OwnedFd = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
        .into();
    let bootstrap = AtomicRenderDomainBootstrap::new(gbm::Device::new(fd).unwrap()).unwrap();
    let mut formats: Vec<_> = bootstrap
        .renderable_dmabuf_formats()
        .iter()
        .copied()
        .filter(|f| f.format.supports_shm_rgb_transfer())
        .collect();
    formats.sort_unstable_by_key(|f| (f.format.as_fourcc(), f.modifier.0));
    formats.dedup();
    eprintln!("native GBM advertised packed RGB formats: {formats:x?}");
    let first = formats
        .first()
        .expect("no native packed RGB import formats");
    let pair = DrmFormatModifierPair {
        fourcc: first.format.as_fourcc(),
        modifier: first.modifier.0,
    };
    let (mut domain, _) = bootstrap.initialize_renderer(64, 64, pair).unwrap();
    let display = domain.native_display.as_ref().unwrap();
    let device = display.render_device.as_ref().unwrap();
    let gl = domain.gl.as_ref().unwrap();
    eprintln!("native RGB probe GPU: {}", unsafe {
        gl.get_parameter_string(glow::RENDERER)
    });
    let mut results = Vec::new();
    let extents = [(64, 64), (128, 256), (257, 129)];
    let import_timing =
        std::env::var("TYPHON_TEST_RGB_IMPORT_TIMING").unwrap_or_else(|_| "early".into());
    assert!(
        matches!(
            import_timing.as_str(),
            "early" | "producer-first" | "submitted" | "completed"
        ),
        "invalid import timing"
    );
    eprintln!("RGB consumer import timing: {import_timing}");
    let controlled = std::env::var_os("TYPHON_TEST_RGB_PENDING_GATE").is_some();
    let suspect = std::env::var_os("TYPHON_TEST_RGB_SUSPECT_REPEAT").is_some();
    let xb24_repeat = std::env::var_os("TYPHON_TEST_RGB_XB24_REPEAT").is_some();
    let ar24_repeat = std::env::var_os("TYPHON_TEST_RGB_AR24_REPEAT").is_some();
    assert!(
        usize::from(controlled)
            + usize::from(suspect)
            + usize::from(xb24_repeat)
            + usize::from(ar24_repeat)
            <= 1,
        "select one diagnostic mode"
    );

    // Test LINEAR even if not advertised; never treat its successful BO
    // allocation alone as an import qualification.
    for format in [
        DrmFormat::Xrgb8888,
        DrmFormat::Xbgr8888,
        DrmFormat::Argb8888,
    ] {
        let mut modifiers: Vec<_> = formats
            .iter()
            .filter(|f| f.format == format)
            .map(|f| f.modifier.0)
            .collect();
        modifiers.push(0);
        modifiers.sort_unstable();
        modifiers.dedup();
        for modifier in modifiers.into_iter().take(32) {
            if (controlled || ar24_repeat)
                && (format != DrmFormat::Argb8888 || modifier != 0x0300000000606010)
            {
                continue;
            }
            if suspect && (format != DrmFormat::Argb8888 || modifier != 0x0300000000606015) {
                continue;
            }

            if xb24_repeat
                && (format != DrmFormat::Xbgr8888
                    || ![0x0300000000606011, 0x0300000000606012].contains(&modifier))
            {
                continue;
            }
            let mut passed = 0;
            let sizes = if xb24_repeat {
                vec![(64, 64); 32]
            } else if ar24_repeat {
                extents.repeat(16)
            } else if suspect {
                vec![(257, 129); 12]
            } else {
                extents.to_vec()
            };
            for (width, height) in sizes.iter().copied() {
                let gbm_format = gbm::Format::try_from(format.as_fourcc()).unwrap();
                let Some(bo) = [
                    gbm::BufferObjectFlags::RENDERING,
                    gbm::BufferObjectFlags::SCANOUT,
                ]
                .into_iter()
                .find_map(|flags| {
                    device
                        .create_buffer_object_with_modifiers2::<()>(
                            width,
                            height,
                            gbm_format,
                            std::iter::once(gbm::Modifier::from(modifier)),
                            flags,
                        )
                        .ok()
                }) else {
                    eprintln!("{format:?} {modifier:#x} {width}x{height}: GBM allocation rejected");
                    continue;
                };
                if bo.plane_count() != 1 || u64::from(bo.modifier()) != modifier {
                    eprintln!(
                        "{format:?} {modifier:#x} {width}x{height}: different layout, rejected"
                    );
                    continue;
                }
                let handle = DmabufBufferHandle::new(
                    BufferSize::new(width, height).unwrap(),
                    format,
                    vec![DmabufPlane::new(
                        bo.fd_for_plane(0).unwrap(),
                        DmabufPlaneDescriptor {
                            plane_index: 0,
                            offset: bo.offset(0),
                            stride: bo.stride_for_plane(0),
                            modifier: DrmModifier(modifier),
                        },
                    )],
                )
                .unwrap();
                let target = if import_timing == "early" {
                    match DmabufRenderTarget::import(
                        &display.egl,
                        display.display,
                        gl,
                        domain.image_target,
                        &handle,
                    ) {
                        Ok(t) => Some(t),
                        Err(error) => {
                            eprintln!("{format:?} {modifier:#x} {width}x{height}: {error}");
                            continue;
                        }
                    }
                } else {
                    None
                };
                let outcome = qualify_native_rgb_source(
                    domain.scene.as_mut().unwrap(),
                    gl,
                    &display.egl,
                    display.display,
                    domain.native_fence_functions,
                    &handle,
                    target.as_ref(),
                );
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, None);
                }
                if let Some(target) = target {
                    target.destroy(gl, &display.egl, display.display);
                }
                match outcome {
                    Ok(()) => {
                        eprintln!(
                            "{format:?} {modifier:#x} {width}x{height}: RGB conversion passed"
                        );
                        passed += 1;
                    }
                    Err(error) => {
                        eprintln!(
                            "{format:?} {modifier:#x} {width}x{height}: RGB conversion rejected: {error}"
                        )
                    }
                }
            }
            if passed == sizes.len() {
                results.push((format, modifier));
            }
            eprintln!(
                "{format:?} {modifier:#x}: {passed}/{} extents passed",
                sizes.len()
            );
        }
    }
    eprintln!("native GBM RGB qualified pairs across all extents: {results:x?}");
    if controlled {
        assert_eq!(results.len(), 1, "controlled fence qualification failed");
        return;
    }
    if suspect || xb24_repeat || ar24_repeat {
        eprintln!("suspect repeat is diagnostic; any failed iteration excludes the pair");
        return;
    }
    assert!(
        results.iter().any(|(format, _)| format.is_opaque_rgb8888()),
        "no opaque RGB pair qualified"
    );
    assert!(
        results
            .iter()
            .any(|(format, _)| *format == DrmFormat::Argb8888),
        "no ARGB pair qualified"
    );
}

#[test]
#[ignore = "requires physical GBM/EGL render qualification; no modeset"]
fn native_gbm_ten_bit_scanout_import_bootstrap() {
    let path = std::env::var("TYPHON_TEST_COLOR_RENDER_NODE")
        .unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let fd: OwnedFd = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
        .into();
    let physical = gbm::Device::new(fd.try_clone().unwrap()).unwrap();
    let (formats_tx, formats_rx) = std::sync::mpsc::sync_channel(1);
    let (pool_tx, pool_rx) = std::sync::mpsc::sync_channel::<(
        DrmFormatModifierPair,
        Vec<AtomicRenderSlotDescriptor>,
        Vec<(OutputSlotId, u64)>,
    )>(1);
    // Duplicate the same open DRM file, just as the native worker does.
    // EGL/GL stays on its owning thread. No DRM master or KMS commit.
    let worker = std::thread::spawn(move || {
        let bootstrap = AtomicRenderDomainBootstrap::new(gbm::Device::new(fd).unwrap()).unwrap();
        formats_tx
            .send(bootstrap.renderable_dmabuf_formats().to_vec())
            .unwrap();
        let (pair, descriptors, identities) = pool_rx.recv().unwrap();
        let allow_yuv = std::env::var_os("TYPHON_TEST_RGB_ONLY_FALLBACK").is_none();
        let (mut domain, info) = bootstrap
            .initialize_renderer_with_yuv_policy(1920, 1080, pair, allow_yuv)
            .unwrap();
        #[cfg(feature = "vulkan-yuv")]
        if oblivion_one::render_backend::vulkan_yuv::experimental_wayland_yuv_enabled() {
            let yuv_count = info
                .dmabuf_feedback
                .formats()
                .iter()
                .filter(|f| {
                    oblivion_one::render_backend::yuv::Yuv420Format::from_fourcc(
                        f.format.as_fourcc(),
                    )
                    .is_some()
                })
                .count();
            eprintln!("qualified YUV formats: {yuv_count}");
            if !allow_yuv {
                assert_eq!(yuv_count, 0);
            }
            if allow_yuv && std::env::var_os("TYPHON_TEST_REQUIRE_YUV").is_some() {
                assert!(yuv_count > 0, "YUV qualification unexpectedly degraded");
            }
        }
        let display = domain.native_display.as_ref().unwrap();
        let context = domain.egl_context.unwrap();
        eprintln!(
            "after renderer init: context_current={} display_current={}",
            display.egl.get_current_context() == Some(context),
            display.egl.get_current_display() == Some(display.display)
        );
        assert_eq!(display.egl.get_current_context(), Some(context));
        assert_eq!(display.egl.get_current_display(), Some(display.display));
        if std::env::var_os("TYPHON_TEST_DROP_EGL_CONTEXT").is_some() {
            display
                .egl
                .make_current(display.display, None, None, None)
                .unwrap();
            assert_eq!(display.egl.get_current_context(), None);
        }
        let foreign = if std::env::var_os("TYPHON_TEST_FOREIGN_EGL_CONTEXT").is_some() {
            let config =
                choose_surfaceless_egl_config(&display.egl, display.display, pair.fourcc).unwrap();
            let other = create_compositor_gles_context(
                &display.egl,
                display.display,
                config,
                EglContextPriorityPolicy::from_environment(),
            )
            .unwrap()
            .context;
            display
                .egl
                .make_current(display.display, None, None, Some(other))
                .unwrap();
            assert_ne!(display.egl.get_current_context(), Some(context));
            Some(other)
        } else {
            None
        };
        domain
            .install_pool(descriptors, 1, &identities)
            .expect("10-bit output pool import");
        let display = domain.native_display.as_ref().unwrap();
        assert_eq!(display.egl.get_current_context(), Some(context));
        if let Some(other) = foreign {
            crate::egl_renderer::destroy_gles_context(&display.egl, display.display, other)
                .unwrap();
        }
        eprintln!("10-bit output pool imported successfully");
        if std::env::var_os("TYPHON_TEST_TEARDOWN_CONTEXT_LOSS").is_some() {
            // Run only in the isolated test process. Destroy the owning context
            // and bind a distinct one, then verify teardown never touches it.
            let display = domain.native_display.as_ref().unwrap();
            let config =
                choose_surfaceless_egl_config(&display.egl, display.display, pair.fourcc).unwrap();
            let other = create_compositor_gles_context(
                &display.egl,
                display.display,
                config,
                EglContextPriorityPolicy::from_environment(),
            )
            .unwrap()
            .context;
            display
                .egl
                .make_current(display.display, None, None, Some(other))
                .unwrap();
            crate::egl_renderer::destroy_gles_context(&display.egl, display.display, context)
                .unwrap();
            assert!(!domain.teardown());
            assert!(
                !domain.teardown(),
                "quarantine evidence must survive a repeated teardown"
            );
            assert!(thread_has_quarantined_render_domain());
            let egl = unsafe { EglInstance::load_required() }.unwrap();
            assert_eq!(egl.get_current_context(), Some(other));
            eprintln!("context loss quarantined; foreign EGL context preserved");
        } else {
            assert!(domain.teardown());
        }
    });
    let visual_rank = |fourcc| {
        [b"XR30", b"XB30", b"AR30", b"AB30"]
            .iter()
            .position(|value| fourcc == u32::from_le_bytes(**value))
    };
    let mut candidates: Vec<_> = formats_rx
        .recv()
        .unwrap()
        .into_iter()
        .filter(|f| {
            visual_rank(f.format.as_fourcc()).is_some() && f.modifier != DrmModifier::INVALID
        })
        .collect();
    candidates.sort_unstable_by_key(|f| {
        (
            f.modifier == DrmModifier::LINEAR,
            visual_rank(f.format.as_fourcc()).unwrap(),
            f.modifier.0,
        )
    });
    let usage = gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING;
    let allocate = |pair: DrmFormatModifierPair| {
        physical.create_buffer_object_with_modifiers2::<()>(
            1920,
            1080,
            gbm::Format::try_from(pair.fourcc).unwrap(),
            std::iter::once(gbm::Modifier::from(pair.modifier)),
            usage,
        )
    };
    let pair = candidates
        .into_iter()
        .find_map(|f| {
            let pair = DrmFormatModifierPair {
                fourcc: f.format.as_fourcc(),
                modifier: f.modifier.0,
            };
            allocate(pair).ok().map(|_| pair)
        })
        .expect("no 10-bit GBM allocation");
    eprintln!(
        "10-bit startup probe fourcc={:?} modifier={:#x}",
        pair.fourcc.to_le_bytes(),
        pair.modifier
    );
    let bos: Vec<_> = (0..EXPLICIT_OUTPUT_SLOT_CAPACITY)
        .map(|_| allocate(pair).unwrap())
        .collect();
    let mut descriptors = Vec::new();
    let mut identities = Vec::new();
    for (index, bo) in bos.iter().enumerate() {
        let id = OutputSlotId::new(index as u8).unwrap();
        let planes = (0..bo.plane_count())
            .map(|i| {
                DmabufPlane::new(
                    bo.fd_for_plane(i as i32).unwrap(),
                    DmabufPlaneDescriptor {
                        plane_index: i,
                        offset: bo.offset(i as i32),
                        stride: bo.stride_for_plane(i as i32),
                        modifier: DrmModifier(u64::from(bo.modifier())),
                    },
                )
            })
            .collect();
        let buffer = DmabufBufferHandle::new(
            BufferSize::new(bo.width(), bo.height()).unwrap(),
            DrmFormat::from_fourcc(bo.format() as u32),
            planes,
        )
        .unwrap();
        identities.push((id, 1));
        descriptors.push(AtomicRenderSlotDescriptor {
            id,
            pool_generation: 1,
            buffer,
        });
    }
    pool_tx.send((pair, descriptors, identities)).unwrap();
    worker.join().unwrap();
}
