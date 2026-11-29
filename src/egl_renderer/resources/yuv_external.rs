//! Qualified direct EGL sampling; separate from ordinary GL_TEXTURE_2D
//! resources so an unsupported consumer can never accidentally bind it.
use super::super::{
    EglInstance, GlProgram, RendererResult,
    native_fence::{NativeFenceFunctions, NativeRenderFence, wait_native_acquire},
};
use super::{
    dmabuf_import::DmabufImporter,
    image::{EglImageResource, destroy_image_resource},
};
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    compositor::RenderableSurface,
    render_backend::{
        buffer::{BufferSize, DmabufBufferHandle, DmabufImageKey, WeakBufferIdentity},
        egl_gles::{EglChromaSiting, EglYuvImportHints, EglYuvRange},
        vulkan_yuv::{
            YuvQualificationProducer, export_dmabuf_read_acquire, import_dmabuf_read_completion,
        },
        yuv::{Chroma420Location, Yuv420Conversion, Yuv420Format, qualification_pixel},
    },
};
use std::{collections::HashMap, os::fd::AsFd};

pub(in crate::egl_renderer) const EXTERNAL_TARGET: u32 = 0x8D65;
pub(super) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("TYPHON_EXPERIMENTAL_EGL_YUV").is_some_and(|v| v == "1"))
}
pub(super) fn qualified_metadata(
    conversion: Yuv420Conversion,
    handle: &DmabufBufferHandle,
) -> bool {
    conversion.format == Yuv420Format::Nv12
        && handle.format().as_fourcc() == u32::from_le_bytes(*b"NV12")
        && conversion.range == EglYuvRange::Limited
        && conversion.chroma_location == Chroma420Location::Type1
        && handle.planes().len() == 2
        && handle
            .planes()
            .iter()
            .all(|p| p.descriptor().modifier.0 == 0)
}
fn import_hints(c: Yuv420Conversion) -> Option<EglYuvImportHints> {
    let [x, y] = c.chroma_location.offset();
    let siting = |v| match v {
        0.0 => Some(EglChromaSiting::Cosited),
        0.5 => Some(EglChromaSiting::Midpoint),
        _ => None,
    };
    Some(EglYuvImportHints {
        matrix: c.matrix,
        range: c.range,
        horizontal: siting(x)?,
        vertical: siting(y)?,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct QualificationKey {
    conversion: Yuv420Conversion,
    modifier: u64,
}

/// Independent, non-shared EGL context for synthetic pixel qualification.
/// Restore the compositor's context even on import/draw failure; no client
/// GL state is touched by the probe. A failed restore is a fatal renderer
/// error, not permission to continue drawing in the probe context.
fn qualify_pixels(
    egl: &EglInstance,
    display: egl::Display,
    key: QualificationKey,
) -> RendererResult<bool> {
    use std::{ffi::c_void, io, ptr};
    let fail = |s: &str| io::Error::other(s);
    let Some(hints) = import_hints(key.conversion) else {
        return Ok(false);
    };
    let (_, dev) = super::super::dmabuf::query_egl_main_device(egl, display)
        .ok_or_else(|| fail("EGL render node unavailable for qualification"))?;
    let producer =
        YuvQualificationProducer::new(i64::from(libc::major(dev)), i64::from(libc::minor(dev)))?;
    let previous = egl
        .get_current_context()
        .ok_or_else(|| fail("no current EGL context"))?;
    if egl.get_current_display() != Some(display) {
        return Err(fail("qualification display differs from current").into());
    }
    let previous_draw = egl.get_current_surface(egl::DRAW);
    let previous_read = egl.get_current_surface(egl::READ);
    let config_id = egl.query_context(display, previous, egl::CONFIG_ID)?;
    let attrs = [egl::CONFIG_ID, config_id, egl::NONE];
    let mut configs = Vec::with_capacity(1);
    egl.choose_config(display, &attrs, &mut configs)?;
    let config = *configs
        .first()
        .ok_or_else(|| fail("no matching EGL config"))?;
    let context = egl.create_context(
        display,
        config,
        None,
        &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
    )?;
    if let Err(e) = egl.make_current(display, None, None, Some(context)) {
        let _ = egl.destroy_context(display, context);
        return Err(e.into());
    }
    let result = (|| -> RendererResult<bool> {
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                egl.get_proc_address(name)
                    .map(|p| p as *const c_void)
                    .unwrap_or(ptr::null())
            })
        };
        if !gl
            .supported_extensions()
            .contains("GL_OES_EGL_image_external_essl3")
        {
            return Ok(false);
        }
        const VS: &str = r#"#version 300 es
out vec2 v_uv;void main(){vec2 p=vec2((gl_VertexID<<1)&2,gl_VertexID&2);v_uv=p;gl_Position=vec4(p*2.0-1.0,0,1);}"#;
        const FS: &str = r#"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision highp float;in vec2 v_uv;uniform samplerExternalOES u_texture;out vec4 color;
void main(){color=texture(u_texture,v_uv);}"#;
        let program = super::super::program::create_program_from_sources(&gl, VS, FS)?;
        let result = (|| -> RendererResult<bool> {
            let vao = unsafe { gl.create_vertex_array().map_err(io::Error::other)? };
            let result = (|| -> RendererResult<bool> {
                unsafe {
                    gl.use_program(Some(program));
                    gl.bind_vertex_array(Some(vao));
                    gl.uniform_1_i32(gl.get_uniform_location(program, "u_texture").as_ref(), 0);
                }
                for (w, h) in [(70, 66), (128, 96)] {
                    let size = BufferSize::new(w, h).unwrap();
                    let source = producer.pattern(key.conversion.format, key.modifier, size)?;
                    let importer =
                        DmabufImporter::new(super::super::load_egl_image_target_texture_2d(egl));
                    let image =
                        importer.create_external_yuv_resource(&gl, egl, display, &source, hints)?;
                    let test = (|| -> RendererResult<bool> {
                        unsafe {
                            let tex = gl.create_texture().map_err(io::Error::other)?;
                            let fbo = match gl.create_framebuffer() {
                                Ok(f) => f,
                                Err(e) => {
                                    gl.delete_texture(tex);
                                    return Err(io::Error::other(e).into());
                                }
                            };
                            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w as i32, h as i32);
                            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                            gl.framebuffer_texture_2d(
                                glow::FRAMEBUFFER,
                                glow::COLOR_ATTACHMENT0,
                                glow::TEXTURE_2D,
                                Some(tex),
                                0,
                            );
                            let complete = gl.check_framebuffer_status(glow::FRAMEBUFFER)
                                == glow::FRAMEBUFFER_COMPLETE;
                            let mut pixels = vec![0u8; (w * h * 4) as usize];
                            if complete {
                                gl.viewport(0, 0, w as i32, h as i32);
                                gl.bind_texture(EXTERNAL_TARGET, Some(image.texture));
                                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                                gl.read_pixels(
                                    0,
                                    0,
                                    w as i32,
                                    h as i32,
                                    glow::RGBA,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelPackData::Slice(Some(&mut pixels)),
                                );
                                gl.bind_texture(EXTERNAL_TARGET, None);
                            }
                            let ok = complete && gl.get_error() == glow::NO_ERROR;
                            gl.delete_framebuffer(fbo);
                            gl.delete_texture(tex);
                            if !ok {
                                return Ok(false);
                            }
                            let valid = pixels.chunks_exact(4).enumerate().all(|(i, p)| {
                                let expected = qualification_pixel(
                                    key.conversion,
                                    size,
                                    i as u32 % w,
                                    i as u32 / w,
                                );
                                p.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2)
                            });
                            Ok(valid)
                        }
                    })();
                    destroy_image_resource(&gl, egl, display, image);
                    if !test? {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            unsafe {
                gl.delete_vertex_array(vao);
            }
            result
        })();
        unsafe {
            gl.delete_program(program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
        result
    })();
    // No shared context: renderer GL state is unchanged on successful restore.
    let restore = egl.make_current(display, previous_draw, previous_read, Some(previous));
    let _ = egl.destroy_context(display, context);
    super::super::gl_dedup::reset_thread();
    restore?;
    result
}

/// Only device identity and plain metadata cross the thread boundary.
/// The worker owns its GBM display, EGL context, Vulkan producer and GL
/// objects; it never borrows the compositor's current context.
#[derive(Clone)]
struct ProbeDevice {
    path: String,
    device: u64,
    renderer: String,
    version: String,
}
impl ProbeDevice {
    fn discover(gl: &glow::Context, egl: &EglInstance, display: egl::Display) -> Option<Self> {
        let (path, device) = super::super::dmabuf::query_egl_main_device(egl, display)?;
        Some(Self {
            path,
            device,
            renderer: unsafe { gl.get_parameter_string(glow::RENDERER) },
            version: unsafe { gl.get_parameter_string(glow::VERSION) },
        })
    }
}
fn worker_qualify(device: ProbeDevice, key: QualificationKey) -> RendererResult<bool> {
    use gbm::AsRaw as _;
    use std::{ffi::c_void, fs::OpenOptions, io, os::fd::OwnedFd, os::unix::fs::MetadataExt, ptr};
    let fd = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&device.path)?;
    if fd.metadata()?.rdev() != device.device {
        return Ok(false);
    }
    let gbm = gbm::Device::new(OwnedFd::from(fd))?;
    let egl =
        unsafe { EglInstance::load_required() }.map_err(|e| io::Error::other(e.to_string()))?;
    let display = unsafe {
        egl.get_platform_display(
            0x31d7,
            gbm.as_raw_mut() as egl::NativeDisplayType,
            &[egl::ATTRIB_NONE],
        )
    }?;
    egl.initialize(display)?;
    let result = (|| -> RendererResult<bool> {
        egl.bind_api(egl::OPENGL_ES_API)?;
        let attrs = [
            egl::RENDERABLE_TYPE,
            egl::OPENGL_ES3_BIT,
            egl::SURFACE_TYPE,
            egl::WINDOW_BIT,
            egl::NONE,
        ];
        let mut configs = Vec::with_capacity(1);
        egl.choose_config(display, &attrs, &mut configs)?;
        let config = *configs
            .first()
            .ok_or_else(|| io::Error::other("no worker GLES config"))?;
        let context = egl.create_context(
            display,
            config,
            None,
            &[egl::CONTEXT_CLIENT_VERSION, 3, egl::NONE],
        )?;
        let result = (|| -> RendererResult<bool> {
            egl.make_current(display, None, None, Some(context))?;
            let gl = unsafe {
                glow::Context::from_loader_function(|name| {
                    egl.get_proc_address(name)
                        .map(|p| p as *const c_void)
                        .unwrap_or(ptr::null())
                })
            };
            if unsafe { gl.get_parameter_string(glow::RENDERER) } != device.renderer
                || unsafe { gl.get_parameter_string(glow::VERSION) } != device.version
                || super::super::dmabuf::query_egl_main_device(&egl, display).map(|(_, d)| d)
                    != Some(device.device)
            {
                return Ok(false);
            }
            qualify_pixels(&egl, display, key)
        })();
        let _ = egl.make_current(display, None, None, None);
        let _ = egl.destroy_context(display, context);
        result
    })();
    let _ = egl.terminate(display);
    result
}

struct ProbeJob {
    key: QualificationKey,
    result: std::sync::mpsc::Receiver<bool>,
}
impl ProbeJob {
    fn spawn(device: ProbeDevice, key: QualificationKey) -> std::io::Result<Self> {
        let (tx, result) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("typhon-yuv-probe".into())
            .spawn(move || {
                let passed = worker_qualify(device, key).unwrap_or(false);
                let _ = tx.send(passed);
            })?;
        Ok(Self { key, result })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ImportKey {
    buffer: DmabufImageKey,
    conversion: Yuv420Conversion,
}
struct Entry {
    image: EglImageResource,
    lifetime: WeakBufferIdentity,
    last_used: u64,
    active_source: Option<DmabufBufferHandle>,
}
#[derive(Clone, Copy)]
pub(in crate::egl_renderer) struct ExternalProgram {
    pub(in crate::egl_renderer) program: GlProgram,
    pub(in crate::egl_renderer) sampler: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) opacity: Option<glow::UniformLocation>,
    pub(in crate::egl_renderer) corner:
        (Option<glow::UniformLocation>, Option<glow::UniformLocation>),
    pub(in crate::egl_renderer) shadow: [Option<glow::UniformLocation>; 3],
    pub(in crate::egl_renderer) capture: [Option<glow::UniformLocation>; 3],
}
impl ExternalProgram {
    fn new(gl: &glow::Context, capture: bool) -> RendererResult<Self> {
        let program = super::super::program::create_external_texture_program(gl, capture)?;
        let loc = |name| unsafe { gl.get_uniform_location(program, name) };
        Ok(Self {
            program,
            sampler: loc("u_texture"),
            opacity: loc("u_opacity"),
            corner: (loc("u_corner_rect"), loc("u_corner_radius")),
            shadow: [
                loc("u_shadow_box"),
                loc("u_shadow_window"),
                loc("u_shadow_params"),
            ],
            capture: [
                loc("u_capture_output_size"),
                loc("u_capture_domain"),
                loc("u_capture_origin_bottom_left"),
            ],
        })
    }
    fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
        }
        crate::gpu_residency::record_gpu_resource_retirement(
            crate::gpu_residency::GpuResourceClass::ShaderProgram,
            None,
        );
    }
}
pub(in crate::egl_renderer) struct ExternalDraw {
    pub(in crate::egl_renderer) texture: glow::Texture,
    pub(in crate::egl_renderer) scene: ExternalProgram,
    pub(in crate::egl_renderer) capture: ExternalProgram,
}
pub(super) struct ExternalYuvStore {
    entries: HashMap<ImportKey, Entry>,
    active: HashMap<u32, ImportKey>,
    frame_serial: u64,
    qualifications: HashMap<QualificationKey, bool>,
    probe_device: Option<ProbeDevice>,
    probe_job: Option<ProbeJob>,
    scene_program: ExternalProgram,
    capture_program: ExternalProgram,
    fences: NativeFenceFunctions,
}
impl ExternalYuvStore {
    pub(super) fn new(
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) -> RendererResult<Self> {
        if !gl
            .supported_extensions()
            .contains("GL_OES_EGL_image_external_essl3")
        {
            return Err(std::io::Error::other("EGL driver not qualified for direct YUV").into());
        }
        let fences = NativeFenceFunctions::load(egl, display)?;
        let scene_program = ExternalProgram::new(gl, false)?;
        let capture_program = match ExternalProgram::new(gl, true) {
            Ok(program) => program,
            Err(error) => {
                scene_program.destroy(gl);
                return Err(error);
            }
        };
        Ok(Self {
            entries: HashMap::new(),
            active: HashMap::new(),
            frame_serial: 0,
            qualifications: HashMap::new(),
            probe_device: ProbeDevice::discover(gl, egl, display),
            probe_job: None,
            scene_program,
            capture_program,
            fences,
        })
    }
    fn poll_qualification(&mut self) {
        use std::sync::mpsc::TryRecvError;
        let Some(job) = self.probe_job.as_ref() else {
            return;
        };
        let passed = match job.result.try_recv() {
            Ok(v) => v,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => false,
        };
        let key = job.key;
        self.probe_job = None;
        self.qualifications.insert(key, passed);
        eprintln!(
            "Typhon EGL YUV worker qualification {:?} modifier={:#x}: {passed}",
            key.conversion, key.modifier
        );
    }

    #[cfg(all(test, feature = "vulkan-yuv-qualification"))]
    pub(super) fn test_wait_qualification(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.probe_job.is_some() {
            self.poll_qualification();
            assert!(
                std::time::Instant::now() < deadline,
                "YUV probe worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    pub(super) fn begin_frame(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) {
        debug_assert!(
            self.active.is_empty() && self.entries.values().all(|e| e.active_source.is_none())
        );
        self.poll_qualification();
        self.frame_serial = self.frame_serial.saturating_add(1);
        let dead: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(id, e)| (!e.lifetime.is_alive()).then_some(id.clone()))
            .collect();
        for id in dead {
            if let Some(e) = self.entries.remove(&id) {
                destroy_image_resource(gl, egl, display, e.image);
            }
        }
    }
    pub(super) fn prepare(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
    ) -> RendererResult<bool> {
        let (Some(conversion), Some(handle)) =
            (surface.buffer.yuv_conversion(), surface.dmabuf_handle())
        else {
            return Ok(false);
        };
        if !qualified_metadata(conversion, handle) {
            return Ok(false);
        }
        let qualification = QualificationKey {
            conversion,
            modifier: handle.planes()[0].descriptor().modifier.0,
        };
        self.poll_qualification();
        if !self.qualifications.contains_key(&qualification) {
            // At most one isolated worker per store, no queue, no waiting.
            // Until a result exists, use the previously qualified Vulkan path.
            if self.probe_job.is_none() && self.qualifications.len() < 12 {
                if let Some(device) = self.probe_device.clone() {
                    match ProbeJob::spawn(device, qualification) {
                        Ok(job) => self.probe_job = Some(job),
                        Err(_) => {
                            self.qualifications.insert(qualification, false);
                        }
                    }
                }
            }
            return Ok(false);
        }
        if !self.qualifications[&qualification] {
            return Ok(false);
        }
        let key = ImportKey {
            buffer: DmabufImageKey::from_handle(surface.buffer_id(), handle),
            conversion,
        };
        // Retain all live rotating video buffers, not only the last attachment.
        // One read fence per unique imported buffer, even if several surfaces
        // reference it during the same frame.
        if let Some(entry) = self.entries.get_mut(&key) {
            if entry.active_source.is_none() {
                wait_native_acquire(egl, display, export_dmabuf_read_acquire(handle)?)?;
                entry.active_source = Some(handle.clone());
            }
            entry.last_used = self.frame_serial;
            self.active.insert(surface.surface_id, key);
            return Ok(true);
        }
        if self.entries.len() >= 32 {
            let evict = self
                .entries
                .iter()
                .filter(|(_, e)| e.active_source.is_none())
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            let Some(evict) = evict else { return Ok(false) };
            if let Some(old) = self.entries.remove(&evict) {
                destroy_image_resource(gl, egl, display, old.image);
            }
        }
        let Some(hints) = import_hints(conversion) else {
            return Ok(false);
        };
        let importer = DmabufImporter::new(super::super::load_egl_image_target_texture_2d(egl));
        // Wait before publishing the resource; failed import safely falls back.
        wait_native_acquire(egl, display, export_dmabuf_read_acquire(handle)?)?;
        let image = importer.create_external_yuv_resource(gl, egl, display, handle, hints)?;
        self.entries.insert(
            key.clone(),
            Entry {
                image,
                lifetime: surface.buffer_identity().downgrade(),
                last_used: self.frame_serial,
                active_source: Some(handle.clone()),
            },
        );
        self.active.insert(surface.surface_id, key);
        Ok(true)
    }
    pub(super) fn draw(&self, id: u32) -> Option<ExternalDraw> {
        let e = self.entries.get(self.active.get(&id)?)?;
        e.active_source.as_ref()?;
        Some(ExternalDraw {
            texture: e.image.texture,
            scene: self.scene_program,
            capture: self.capture_program,
        })
    }
    pub(super) fn finish_frame(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) {
        self.active.clear();
        if !self.entries.values().any(|e| e.active_source.is_some()) {
            return;
        }
        let completion = NativeRenderFence::export_submission_fd(egl, display, gl, self.fences);
        let mut failed = completion.is_err();
        let mut sources = Vec::new();
        for e in self.entries.values_mut() {
            if let Some(handle) = e.active_source.take() {
                if let Ok(fd) = completion.as_ref() {
                    if import_dmabuf_read_completion(&handle, fd.as_fd()).is_err() {
                        failed = true;
                    }
                }
                sources.push(handle);
            }
        }
        // Keep all source handles alive until the fence is attached, or
        // until exceptional synchronous completion has finished.
        if failed {
            unsafe { gl.finish() };
        }
        drop(sources);
    }
    pub(super) fn destroy(mut self, gl: &glow::Context, egl: &EglInstance, display: egl::Display) {
        self.finish_frame(gl, egl, display);
        for (_, e) in self.entries.drain() {
            destroy_image_resource(gl, egl, display, e.image);
        }
        self.scene_program.destroy(gl);
        self.capture_program.destroy(gl);
    }
}

#[cfg(all(test, feature = "vulkan-yuv-qualification"))]
mod runtime_probe_tests {
    use super::*;
    use oblivion_one::render_backend::egl_gles::EglYuvMatrix;
    #[test]
    #[ignore = "real EGL/Vulkan runtime capability qualification"]
    fn external_yuv_runtime_probe_reports_exact_device_capabilities() {
        let h = super::super::super::tests::GlesEffectTestHarness::new(64, 64);
        let previous = h.egl.get_current_context();
        let mut qualified = 0;
        for format in [Yuv420Format::Nv12, Yuv420Format::P010] {
            for modifier in [0, 0x0300000000606011] {
                for matrix in [
                    EglYuvMatrix::Bt601,
                    EglYuvMatrix::Bt709,
                    EglYuvMatrix::Bt2020,
                ] {
                    for range in [EglYuvRange::Limited, EglYuvRange::Full] {
                        let conversion = Yuv420Conversion {
                            format,
                            matrix,
                            range,
                            chroma_location: Chroma420Location::Type1,
                        };
                        let result = qualify_pixels(
                            &h.egl,
                            h.display,
                            QualificationKey {
                                conversion,
                                modifier,
                            },
                        );
                        assert_eq!(h.egl.get_current_context(), previous);
                        eprintln!(
                            "runtime capability {conversion:?} modifier={modifier:#x}: {result:?}"
                        );
                        if matches!(result, Ok(true)) {
                            qualified += 1;
                        }
                    }
                }
            }
        }
        eprintln!("runtime capability qualified={qualified}/24");
        assert!(qualified > 0, "no qualified external YUV combinations");
    }
}
