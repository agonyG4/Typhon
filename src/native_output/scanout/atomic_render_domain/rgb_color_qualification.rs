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
