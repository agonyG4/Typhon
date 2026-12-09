//! Explicit, isolated physical qualification. Never starts the compositor.
use super::*;
use oblivion_one::render_backend::{
    buffer::{
        BufferSize, DmabufBufferHandle, DmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
    },
    vulkan_yuv::cursor_transfer::{CursorTransferCompletion, VulkanCursorTransfer},
};
use std::os::fd::{AsRawFd, OwnedFd};

fn export_bo(bo: &gbm::BufferObject<()>) -> DmabufBufferHandle {
    assert_eq!(bo.plane_count(), 1);
    DmabufBufferHandle::new(
        BufferSize::new(bo.width(), bo.height()).unwrap(),
        DrmFormat::Argb8888,
        vec![DmabufPlane::new(
            bo.fd_for_plane(0).unwrap(),
            DmabufPlaneDescriptor {
                plane_index: 0,
                offset: bo.offset(0),
                stride: bo.stride_for_plane(0),
                modifier: DrmModifier(u64::from(bo.modifier())),
            },
        )],
    )
    .unwrap()
}

fn complete(backend: &mut VulkanCursorTransfer, result: CursorTransferCompletion) {
    if let CursorTransferCompletion::SyncFile(fd) = result {
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut p, 1, 5000) }, 1);
        assert_ne!(p.revents & libc::POLLIN, 0);
        assert_eq!(
            p.revents & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP),
            0
        );
    }
    backend.drain(5_000_000_000).unwrap();
}

#[test]
#[ignore = "requires real GPU and explicit isolated GBM/EGL/Vulkan interop"]
fn cursor_vulkan_transfer_real_gles_roundtrip_and_reuse() {
    let node = std::env::var("TYPHON_CURSOR_PROBE_RENDER_NODE")
        .unwrap_or_else(|_| "/dev/dri/renderD128".into());
    let fd: OwnedFd = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node)
        .unwrap()
        .into();
    let gbm = gbm::Device::new(fd).unwrap();
    let bootstrap = AtomicRenderDomainBootstrap::new(gbm).unwrap();
    let candidates: Vec<_> = bootstrap
        .renderable_dmabuf_formats()
        .iter()
        .copied()
        .filter(|format| format.format == DrmFormat::Argb8888)
        .collect();
    let first = candidates.first().expect("no renderable ARGB modifier");
    let pair = DrmFormatModifierPair {
        fourcc: first.format.as_fourcc(),
        modifier: first.modifier.0,
    };
    let (mut domain, _) = bootstrap.initialize_renderer(64, 64, pair).unwrap();
    assert!(domain.cursor_vulkan_transfer.is_none());
    domain.ensure_cursor_vulkan_transfer().unwrap();
    domain.ensure_cursor_vulkan_transfer().unwrap();
    let device = domain
        .native_display
        .as_ref()
        .unwrap()
        .render_device
        .as_ref()
        .unwrap();
    let backend = domain.cursor_vulkan_transfer.as_ref().unwrap();
    let mut modifiers: Vec<_> = candidates
        .iter()
        .filter(|format| backend.roundtrip_modifier_supported(format.modifier))
        .map(|format| format.modifier.0)
        .collect();
    // Prefer tiled allocations for this test, specifically exercise the
    // transfer path that the implicit GBM choice failed to qualify.
    modifiers.sort_unstable_by_key(|modifier| (*modifier == 0, *modifier));
    eprintln!("common EGL/Vulkan transfer modifiers: {modifiers:x?}");
    let src_bo = modifiers
        .into_iter()
        .find_map(|modifier| {
            device
                .create_buffer_object_with_modifiers2::<()>(
                    64,
                    64,
                    gbm::Format::Argb8888,
                    std::iter::once(gbm::Modifier::from(modifier)),
                    gbm::BufferObjectFlags::RENDERING,
                )
                .ok()
        })
        .expect("no common renderable allocation");
    let dst_bo = device
        .create_buffer_object_with_modifiers2::<()>(
            64,
            64,
            gbm::Format::Argb8888,
            std::iter::once(gbm::Modifier::from(0u64)),
            gbm::BufferObjectFlags::SCANOUT,
        )
        .unwrap();
    let src = export_bo(&src_bo);
    let dst = export_bo(&dst_bo);
    assert_eq!(dst.planes()[0].descriptor().modifier, DrmModifier::LINEAR);
    eprintln!(
        "source modifier={:#x} destination modifier={:#x}",
        src.planes()[0].descriptor().modifier.0,
        dst.planes()[0].descriptor().modifier.0
    );
    let display = domain.native_display.as_ref().unwrap();
    let gl = domain.gl.as_ref().unwrap();
    eprintln!("GLES renderer: {}", unsafe {
        gl.get_parameter_string(glow::RENDERER)
    });
    let target = crate::egl_renderer::screencopy_blit::DmabufRenderTarget::import(
        &display.egl,
        display.display,
        gl,
        domain.image_target,
        &src,
    )
    .unwrap();
    let backend = domain.cursor_vulkan_transfer.as_mut().unwrap();
    // Two different source images on the same BO exercise exact imported
    // image and command slot reuse without losing producer synchronization.
    let expected = [32u8, 64, 96, 128];
    for [r, g, b, a] in [[64u8, 128, 192, 255], expected] {
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer()));
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::DITHER);
            gl.color_mask(true, true, true, true);
            gl.clear_color(
                r as f32 / 255.0,
                g as f32 / 255.0,
                b as f32 / 255.0,
                a as f32 / 255.0,
            );
            gl.clear(glow::COLOR_BUFFER_BIT);
            // No readback or glFinish before exporting the acquire fence.
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        let acquire = NativeRenderFence::export_submission_fd(
            &display.egl,
            display.display,
            gl,
            domain.native_fence_functions,
        )
        .unwrap();
        let submission = backend.submit(&src, &dst, Some(acquire), None).unwrap();
        complete(backend, submission);
    }
    assert_eq!(backend.stats(), (2, 1, 2));
    // Erase the GLES source; only the LINEAR backing now contains the result.
    unsafe {
        gl.clear_color(0.0, 0.0, 0.0, 0.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.finish();
    }
    let copied_back = backend
        .copy_back_for_qualification(&dst, &src, None)
        .unwrap();
    complete(backend, copied_back);
    let mut pixels = vec![0u8; 64 * 64 * 4];
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer()));
        gl.read_pixels(
            0,
            0,
            64,
            64,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixels)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    assert!(
        pixels.chunks_exact(4).all(|pixel| pixel == expected),
        "copy back mismatch: expected {expected:?}, first={:?}",
        &pixels[..4]
    );
    eprintln!(
        "4096 pixels matched {expected:?}; stats {:?}",
        backend.stats()
    );
    // Now exercise the production two-stage normalization routine itself,
    // with real DMA-BUFs and fences, but a mock framebuffer ID (no DRM master).
    target.destroy(gl, &display.egl, display.display);
    let plan = crate::egl_renderer::cursor_gpu::CursorGpuPlan::new(
        oblivion_one::cursor_geometry::CursorSize::new(64, 64),
        1,
        wayland_server::protocol::wl_output::Transform::_90,
        oblivion_one::cursor_geometry::CursorHotspot::new(0, 0),
        1.0,
        (64, 64),
    )
    .unwrap();
    // Measure isolated warm image conversion, not pointer motion latency.
    // The first run warms the shader, Vulkan imports and intermediate.
    let mut submission_us = Vec::new();
    let mut completion_us = Vec::new();
    for iteration in 0..=32 {
        let acquire =
            oblivion_one::render_backend::vulkan_yuv::export_dmabuf_read_acquire(&src).unwrap();
        let (reservation, source, owners, _pool) =
            crate::native_output::output::cursor_gpu_pool::qualification_cursor_transfer_fixture(
                src.clone(),
                dst.clone(),
                acquire,
                plan,
            );
        let id = source.key.buffer_id;
        let start = std::time::Instant::now();
        let mut ticket = domain.render_cursor_gpu(reservation, source).unwrap();
        let submitted = start.elapsed().as_micros();
        assert!(ticket.uses_vulkan());
        assert!(owners.holds(id));
        let mut p = libc::pollfd {
            fd: ticket.completion_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut p, 1, 5000) }, 1);
        let prepared = ticket
            .try_finish()
            .unwrap()
            .expect("completed two-stage normalization");
        let completed = start.elapsed().as_micros();
        assert!(!owners.holds(id));
        drop(prepared);
        domain
            .cursor_vulkan_transfer
            .as_mut()
            .unwrap()
            .drain(5_000_000_000)
            .unwrap();
        if iteration > 0 {
            submission_us.push(submitted);
            completion_us.push(completed);
        }
    }
    submission_us.sort_unstable();
    completion_us.sort_unstable();
    let report = |name: &str, values: &[u128]| {
        let percentile = |p: usize| values[(values.len() * p).div_ceil(100).saturating_sub(1)];
        eprintln!(
            "cursor Vulkan warm {name}: n={} p50={}us p95={}us p99={}us",
            values.len(),
            percentile(50),
            percentile(95),
            percentile(99)
        );
    };
    report("submission", &submission_us);
    report("completion", &completion_us);
    eprintln!("production normalization tickets completed, client leases released");
    drop(domain);
}
