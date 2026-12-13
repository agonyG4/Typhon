use super::*;

pub(super) fn opaque_handoff_black(format:u32)->Option<u32>{
    match &format.to_le_bytes() {
        b"XR24"|b"XB24"|b"XR30"|b"XB30"=>Some(0),
        b"AR24"|b"AB24"=>Some(0xff00_0000),
        b"AR30"|b"AB30"=>Some(0xc000_0000),
        _=>None,
    }
}

#[cfg(test)]
#[test]
fn handoff_black_supports_rgb_and_bgr_in_both_depths(){
    for (fourcc,black) in [(b"XR24",0),(b"XB24",0),(b"XR30",0),(b"XB30",0),
        (b"AR24",0xff00_0000),(b"AB24",0xff00_0000),(b"AR30",0xc000_0000),(b"AB30",0xc000_0000)]{
        assert_eq!(opaque_handoff_black(u32::from_le_bytes(*fourcc)),Some(black));
    }
    assert_eq!(opaque_handoff_black(u32::from_le_bytes(*b"NV12")),None);
}

pub(crate) struct DumbFramebuffer {
    pub(crate) fd: RawFd,
    pub(crate) handle: u32,
    pub(crate) fb_id: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pitch: u32,
    pub(crate) size: usize,
    pub(crate) mapping: *mut c_void,
    pub(crate) drm_cleanup_armed: bool,
}

impl DumbFramebuffer {
    pub(crate) fn create(file: &fs::File, width: u32, height: u32) -> io::Result<Self> {
        Self::create_with_format(file,width,height,None)
    }
    pub(crate) fn create_handoff_black(file:&fs::File,width:u32,height:u32,format:u32)->io::Result<Self>{
        let alpha=opaque_handoff_black(format).ok_or_else(||io::Error::other(format!(
            "unsupported handoff format {}",String::from_utf8_lossy(&format.to_le_bytes()))))?;
        let buffer=Self::create_with_format(file,width,height,Some(format))?;
        // All bytes are overwritten; no sensitive greeter pixels cross UIDs.
        unsafe{std::ptr::write_bytes(buffer.mapping.cast::<u8>(),0,buffer.size);}
        if alpha!=0 {
            let bytes=unsafe{std::slice::from_raw_parts_mut(buffer.mapping.cast::<u8>(),buffer.size)};
            for pixel in bytes.chunks_exact_mut(4){pixel.copy_from_slice(&alpha.to_le_bytes());}
        }
        Ok(buffer)
    }
    fn create_with_format(file:&fs::File,width:u32,height:u32,format:Option<u32>)->io::Result<Self>{
        let dumb = drm_ffi::mode::dumbbuffer::create(file.as_fd(), width, height, 32, 0)?;
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::FallbackScanoutBacking,
            Some(dumb.size),
        );
        let fb = match if let Some(format)=format{
            drm_ffi::mode::add_fb2(file.as_fd(),width,height,format,
                &[dumb.handle,0,0,0],&[dumb.pitch,0,0,0],&[0;4],&[0;4],0).map(|fb|fb.fb_id)
        }else{
            drm_ffi::mode::add_fb(file.as_fd(),width,height,dumb.pitch,32,24,dumb.handle).map(|fb|fb.fb_id)
        } {
            Ok(fb) => fb,
            Err(error) => {
                let _ = drm_ffi::mode::dumbbuffer::destroy(file.as_fd(), dumb.handle);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::FallbackScanoutBacking,
                    Some(dumb.size),
                );
                return Err(error);
            }
        };
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
            None,
        );
        let map = match drm_ffi::mode::dumbbuffer::map(file.as_fd(), dumb.handle, 0, 0) {
            Ok(map) => map,
            Err(error) => {
                let _ = drm_ffi::mode::rm_fb(file.as_fd(), fb);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
                    None,
                );
                let _ = drm_ffi::mode::dumbbuffer::destroy(file.as_fd(), dumb.handle);
                crate::gpu_residency::record_gpu_resource_retirement(
                    crate::gpu_residency::GpuResourceClass::FallbackScanoutBacking,
                    Some(dumb.size),
                );
                return Err(error);
            }
        };
        let mapping = unsafe {
            libc::mmap(
                ptr::null_mut(),
                dumb.size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                map.offset as libc::off_t,
            )
        };
        if mapping == libc::MAP_FAILED {
            let error = io::Error::last_os_error();
            let _ = drm_ffi::mode::rm_fb(file.as_fd(), fb);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
                None,
            );
            let _ = drm_ffi::mode::dumbbuffer::destroy(file.as_fd(), dumb.handle);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::FallbackScanoutBacking,
                Some(dumb.size),
            );
            return Err(error);
        }

        Ok(Self {
            fd: file.as_raw_fd(),
            handle: dumb.handle,
            fb_id: fb,
            width,
            height,
            pitch: dumb.pitch,
            size: dumb.size as usize,
            mapping,
            drm_cleanup_armed: true,
        })
    }

    pub(crate) fn close_preserving_scanout(&mut self)->io::Result<()> {
        close_framebuffer_preserving_scanout(self.fd,self.fb_id)?;
        self.drm_cleanup_armed=false;
        Ok(())
    }

    pub(crate) fn paint_server_frame(
        &mut self,
        renderer: &mut NativeFrameRenderer,
        resolved_scene: &ResolvedNativeFrameScene<'_>,
        server: &OwnCompositorServer,
        input_state: &NativeInputState,
        cursor_mode: NativeCursorRenderMode,
        damage: &NativeOutputDamage,
    ) -> io::Result<NativePaintStats> {
        let total_start = Instant::now();
        let render_start = Instant::now();
        let rendered = renderer.render_server_frame(
            self.width,
            self.height,
            resolved_scene,
            server,
            input_state,
            cursor_mode,
        );
        let render_us = elapsed_micros(render_start);
        let bytes = unsafe { slice::from_raw_parts_mut(self.mapping.cast::<u8>(), self.size) };
        let copy_start = Instant::now();
        let copy_bytes = copy_argb_frame_to_xrgb_mapping_damage(
            rendered.pixels,
            self.width,
            self.height,
            self.pitch,
            bytes,
            damage.frame_copy_damage_for_scene(rendered.scene_rebuild_kind),
        )?;
        let copy_us = elapsed_micros(copy_start);
        Ok(NativePaintStats {
            backend: NativeScanoutKind::DumbFramebuffer,
            scanout_format: None,
            width: self.width,
            height: self.height,
            bytes: self.size,
            copy_bytes,
            write_bytes: 0,
            gpu_draw_us: 0,
            egl_swap_us: 0,
            shm_upload_bytes: 0,
            dmabuf_imports: 0,
            dmabuf_reuses: 0,
            dmabuf_import_failures: 0,
            dmabuf_cache_entries: 0,
            dmabuf_cache_peak_entries: 0,
            dmabuf_cache_evictions: 0,
            dmabuf_current_resource_reuses: 0,
            dmabuf_cache_hits: 0,
            dmabuf_cache_misses: 0,
            dmabuf_cache_insertions: 0,
            dmabuf_cache_evictions_dead: 0,
            dmabuf_cache_evictions_surface_bound: 0,
            dmabuf_cache_evictions_surface_destroyed: 0,
            dmabuf_cache_max_entries_for_one_surface: 0,
            surface_resource_candidates: 0,
            surface_resource_consumers: 0,
            surface_resource_deferred: 0,
            shm_full_resyncs: 0,
            scene_rebuild: rendered.scene_rebuild_kind,
            frame_copy: rendered.frame_copy_kind,
            total_us: elapsed_micros(total_start),
            render_us,
            copy_us,
            write_us: 0,
            gles_repaint: None,
            swap_with_damage_used: false,
        })
    }
}

impl Drop for DumbFramebuffer {
    fn drop(&mut self) {
        let _ = unsafe { libc::munmap(self.mapping, self.size) };
        if self.drm_cleanup_armed {
            let fd = unsafe { BorrowedFd::borrow_raw(self.fd) };
            let _ = drm_ffi::mode::rm_fb(fd, self.fb_id);
            let _ = drm_ffi::mode::dumbbuffer::destroy(fd, self.handle);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::DrmFramebuffer,
            None,
        );
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::FallbackScanoutBacking,
            Some(self.size as u64),
        );
    }
}

pub(crate) fn probe_native_egl_gbm_device(
    bootstrap: &NativeOutputBootstrap,
    perf: &NativePerfLogger,
) {
    if !perf.enabled_for("native.egl_probe") {
        return;
    }
    if bootstrap.kms_device.is_none() || bootstrap.render_device.is_none() {
        perf.log("native.egl_probe", || {
            vec![
                NativePerfField::str("status", "skipped"),
                NativePerfField::str("reason", "missing_kms_or_render_device"),
            ]
        });
        return;
    }

    let kms_device = bootstrap.kms_device.as_deref().unwrap();
    let render_device = bootstrap.render_device.as_deref().unwrap();

    let egl = match unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() } {
        Ok(egl) => egl,
        Err(e) => {
            perf.log("native.egl_probe", || {
                vec![
                    NativePerfField::str("status", "failed"),
                    NativePerfField::str("reason", "egl_load_failed"),
                    NativePerfField::str("error", e.to_string()),
                ]
            });
            return;
        }
    };

    let display_fd = match OpenOptions::new().read(true).write(true).open(kms_device) {
        Ok(fd) => fd,
        Err(e) => {
            perf.log("native.egl_probe", || {
                vec![
                    NativePerfField::str("status", "failed"),
                    NativePerfField::str("reason", "kms_device_open_failed"),
                    NativePerfField::str("device", kms_device.display().to_string()),
                    NativePerfField::str("error", e.to_string()),
                ]
            });
            return;
        }
    };
    let gbm_device = match gbm::Device::new(display_fd) {
        Ok(device) => device,
        Err(e) => {
            perf.log("native.egl_probe", || {
                vec![
                    NativePerfField::str("status", "failed"),
                    NativePerfField::str("reason", "gbm_device_create_failed"),
                    NativePerfField::str("device", kms_device.display().to_string()),
                    NativePerfField::str("error", e.to_string()),
                ]
            });
            return;
        }
    };

    const EGL_PLATFORM_GBM_KHR: egl::Enum = 0x31d7;
    // The GBM platform native display is the gbm_device pointer. Passing the
    // integer DRM fd as a pointer makes the probe succeed/fail for the wrong
    // reason on different EGL stacks.
    let display = match unsafe {
        egl.get_platform_display(
            EGL_PLATFORM_GBM_KHR,
            gbm_device.as_raw_mut() as egl::NativeDisplayType,
            &[egl::ATTRIB_NONE],
        )
    } {
        Ok(display) => display,
        Err(_) => {
            perf.log("native.egl_probe", || {
                vec![
                    NativePerfField::str("status", "failed"),
                    NativePerfField::str("reason", "get_platform_display_failed"),
                ]
            });
            return;
        }
    };

    let (major, minor) = match egl.initialize(display) {
        Ok(version) => version,
        Err(_) => {
            perf.log("native.egl_probe", || {
                vec![
                    NativePerfField::str("status", "failed"),
                    NativePerfField::str("reason", "egl_initialize_failed"),
                ]
            });
            let _ = egl.terminate(display);
            return;
        }
    };

    let vendor_str = egl
        .query_string(Some(display), egl::VENDOR)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let version_str = egl
        .query_string(Some(display), egl::VERSION)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext_str = egl
        .query_string(Some(display), egl::EXTENSIONS)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();

    let has_dmabuf_import = ext_str.contains("EGL_EXT_image_dma_buf_import");
    let has_dmabuf_import_modifiers = ext_str.contains("EGL_EXT_image_dma_buf_import_modifiers");
    let has_native_fence_sync =
        ext_str.contains("EGL_ANDROID_native_fence_sync") || ext_str.contains("EGL_KHR_fence_sync");
    let has_surfaceless = ext_str.contains("EGL_KHR_surfaceless_context");
    let has_pbuffer = ext_str.contains("EGL_KHR_pbuffer_context");

    let config_count = egl.get_config_count(display).unwrap_or_default();
    let has_config = config_count > 0;
    let has_native_xrgb_config =
        choose_native_egl_config(&egl, display, gbm::Format::Xrgb8888 as u32).is_ok();
    let has_native_argb_config =
        choose_native_egl_config(&egl, display, gbm::Format::Argb8888 as u32).is_ok();
    let usage = gbm::BufferObjectFlags::SCANOUT | gbm::BufferObjectFlags::RENDERING;
    let selected_native_format =
        choose_native_egl_gbm_format_config(&egl, display, &gbm_device, usage)
            .ok()
            .map(|format_config| format_config.format as u32);

    let feedback = query_egl_dmabuf_feedback(&egl, display);
    let (main_device_path, main_device) = query_egl_main_device(&egl, display)
        .map(|(path, device)| (Some(path), Some(device)))
        .unwrap_or((None, None));

    let table_format_count = feedback.format_table_formats().len();
    let tranche_format_count = feedback.formats().len();
    let has_nvidia_modifiers = feedback
        .formats()
        .iter()
        .any(|f| (f.modifier.0 & 0xff00_0000_0000_0000) == 0x0300_0000_0000_0000);

    perf.log("native.egl_probe", || {
        vec![
            NativePerfField::str("status", "success"),
            NativePerfField::str("vendor", &vendor_str),
            NativePerfField::str("version", &version_str),
            NativePerfField::str("kms_device", kms_device.display().to_string()),
            NativePerfField::str("render_device", render_device.display().to_string()),
            NativePerfField::u64("major", major as u64),
            NativePerfField::u64("minor", minor as u64),
            NativePerfField::bool("has_config", has_config),
            NativePerfField::bool("has_native_xrgb_config", has_native_xrgb_config),
            NativePerfField::bool("has_native_argb_config", has_native_argb_config),
            NativePerfField::str(
                "selected_native_format",
                selected_native_format
                    .map(native_visual_label)
                    .unwrap_or_else(|| "none".to_string()),
            ),
            NativePerfField::u64("config_count", config_count as u64),
            NativePerfField::bool("dmabuf_import", has_dmabuf_import),
            NativePerfField::bool("dmabuf_import_modifiers", has_dmabuf_import_modifiers),
            NativePerfField::bool("native_fence_sync", has_native_fence_sync),
            NativePerfField::bool("surfaceless_context", has_surfaceless),
            NativePerfField::bool("pbuffer_context", has_pbuffer),
            NativePerfField::u64("table_format_count", table_format_count as u64),
            NativePerfField::u64("tranche_format_count", tranche_format_count as u64),
            NativePerfField::bool("has_nvidia_modifiers", has_nvidia_modifiers),
            NativePerfField::str(
                "main_device",
                main_device
                    .map(|d| d.to_string())
                    .unwrap_or("none".to_string()),
            ),
            NativePerfField::str(
                "main_device_path",
                main_device_path.unwrap_or("none".to_string()),
            ),
        ]
    });

    let _ = egl.terminate(display);
}

#[cfg(test)]
pub(crate) fn copy_argb_frame_to_xrgb_mapping(
    frame: &[u32],
    width: u32,
    height: u32,
    pitch: u32,
    bytes: &mut [u8],
) -> io::Result<()> {
    copy_argb_frame_to_xrgb_mapping_damage(
        frame,
        width,
        height,
        pitch,
        bytes,
        NativeFrameCopyDamage::Full,
    )
    .map(|_| ())
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum NativeFrameCopyDamage<'a> {
    Full,
    Rects(&'a [NativeDamageRect]),
}

pub(crate) fn copy_argb_frame_to_xrgb_mapping_damage(
    frame: &[u32],
    width: u32,
    height: u32,
    pitch: u32,
    bytes: &mut [u8],
    damage: NativeFrameCopyDamage<'_>,
) -> io::Result<usize> {
    let row_bytes = width
        .checked_mul(4)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| io::Error::other("native framebuffer row width overflow"))?;
    let pitch =
        usize::try_from(pitch).map_err(|_| io::Error::other("invalid framebuffer pitch"))?;
    let output_width = width;
    let output_height = height;
    let row_pixels = usize::try_from(width)
        .map_err(|_| io::Error::other("native framebuffer width overflow"))?;
    let height = usize::try_from(height)
        .map_err(|_| io::Error::other("native framebuffer height overflow"))?;
    let pixel_count = row_pixels
        .checked_mul(height)
        .ok_or_else(|| io::Error::other("native framebuffer source overflow"))?;
    if frame.len() < pixel_count {
        return Err(io::Error::other("native framebuffer source is too small"));
    }
    let frame_bytes_len = pixel_count
        .checked_mul(mem::size_of::<u32>())
        .ok_or_else(|| io::Error::other("native framebuffer source byte overflow"))?;
    // XRGB ignores the high byte, so the native ARGB words can be copied as-is.
    let frame_bytes =
        unsafe { slice::from_raw_parts(frame.as_ptr().cast::<u8>(), frame_bytes_len) };

    let full_copy_bytes = row_bytes
        .checked_mul(height)
        .ok_or_else(|| io::Error::other("native framebuffer full copy overflow"))?;
    let full_rect;
    let damage_rects = match damage {
        NativeFrameCopyDamage::Full => {
            full_rect = [NativeDamageRect {
                x: 0,
                y: 0,
                width: output_width,
                height: output_height,
            }];
            &full_rect[..]
        }
        NativeFrameCopyDamage::Rects(rects)
            if damage_rect_copy_bytes(rects, output_width, output_height)? >= full_copy_bytes =>
        {
            full_rect = [NativeDamageRect {
                x: 0,
                y: 0,
                width: output_width,
                height: output_height,
            }];
            &full_rect[..]
        }
        NativeFrameCopyDamage::Rects(rects) => rects,
    };

    let mut copied = 0usize;
    for rect in damage_rects {
        let Some(rect) = rect.clipped_to_output(width, height as u32) else {
            continue;
        };
        let left = usize::try_from(rect.x)
            .map_err(|_| io::Error::other("native framebuffer damage x overflow"))?;
        let top = usize::try_from(rect.y)
            .map_err(|_| io::Error::other("native framebuffer damage y overflow"))?;
        let rect_width = usize::try_from(rect.width)
            .map_err(|_| io::Error::other("native framebuffer damage width overflow"))?;
        let rect_height = usize::try_from(rect.height)
            .map_err(|_| io::Error::other("native framebuffer damage height overflow"))?;
        let rect_row_bytes = rect_width
            .checked_mul(mem::size_of::<u32>())
            .ok_or_else(|| io::Error::other("native framebuffer damage row overflow"))?;

        for y in top..top.saturating_add(rect_height) {
            let dst_start = y
                .checked_mul(pitch)
                .and_then(|value| value.checked_add(left.saturating_mul(mem::size_of::<u32>())))
                .ok_or_else(|| io::Error::other("native framebuffer pitch overflow"))?;
            let dst_end = dst_start
                .checked_add(rect_row_bytes)
                .ok_or_else(|| io::Error::other("native framebuffer row overflow"))?;
            let Some(dst_row) = bytes.get_mut(dst_start..dst_end) else {
                return Err(io::Error::other("native framebuffer mapping is too small"));
            };
            let src_start = y
                .checked_mul(row_bytes)
                .and_then(|value| value.checked_add(left.saturating_mul(mem::size_of::<u32>())))
                .ok_or_else(|| io::Error::other("native framebuffer source overflow"))?;
            let src_end = src_start
                .checked_add(rect_row_bytes)
                .ok_or_else(|| io::Error::other("native framebuffer source overflow"))?;
            dst_row.copy_from_slice(&frame_bytes[src_start..src_end]);
            copied = copied.saturating_add(rect_row_bytes);
        }
    }
    Ok(copied)
}

pub(crate) fn damage_rect_copy_bytes(
    rects: &[NativeDamageRect],
    output_width: u32,
    output_height: u32,
) -> io::Result<usize> {
    let mut bytes = 0usize;
    for rect in rects {
        let Some(rect) = rect.clipped_to_output(output_width, output_height) else {
            continue;
        };
        let rect_width = usize::try_from(rect.width)
            .map_err(|_| io::Error::other("native framebuffer damage width overflow"))?;
        let rect_height = usize::try_from(rect.height)
            .map_err(|_| io::Error::other("native framebuffer damage height overflow"))?;
        let rect_bytes = rect_width
            .checked_mul(rect_height)
            .and_then(|pixels| pixels.checked_mul(mem::size_of::<u32>()))
            .ok_or_else(|| io::Error::other("native framebuffer damage byte overflow"))?;
        bytes = bytes
            .checked_add(rect_bytes)
            .ok_or_else(|| io::Error::other("native framebuffer damage byte overflow"))?;
    }
    Ok(bytes)
}

pub(super) fn close_framebuffer_preserving_scanout(fd:RawFd,framebuffer:u32)->io::Result<()>{
        // Linux DRM_IOCTL_MODE_CLOSEFB uses the kernel's typed UAPI.
        // Refuse the optimization on architectures with a different ioctl ABI.
        #[cfg(not(any(target_arch="x86_64",target_arch="aarch64")))]
        return Err(io::Error::new(io::ErrorKind::Unsupported,"CLOSEFB ioctl ABI"));
        #[cfg(any(target_arch="x86_64",target_arch="aarch64"))]
        let rc={
            let mut arg=drm_sys::drm_mode_closefb{fb_id:framebuffer,pad:0};
            let request=(3u64<<30)|((std::mem::size_of::<drm_sys::drm_mode_closefb>() as u64)<<16)
                |(u64::from(drm_sys::DRM_IOCTL_BASE)<<8)|0xd0;
            unsafe{libc::ioctl(fd,request as libc::c_ulong,&mut arg)}
        };
        if rc<0{return Err(io::Error::last_os_error());}
    Ok(())
}
