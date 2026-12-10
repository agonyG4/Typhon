//! Explicit nonidentity surface conversion before ordinary sampling,
//! effects and composition. Internal packed SHM / qualified packed DMA-BUF.
//! Default sRGB never allocates a converter or intermediate texture.
use crate::egl_renderer::{
    EglInstance,
    native_fence::{NativeFenceFunctions, NativeRenderFence, wait_native_acquire},
};
use crate::egl_renderer::{
    RendererResult,
    color_transform::{GlesRgbTransform, OPAQUE_RGB_GLSL},
};
use crate::gpu_residency::{
    GpuResourceClass as Class, record_gpu_resource_allocation as alloc,
    record_gpu_resource_retirement as retire,
};
use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    compositor::RenderableSurface,
    native::kms::color_transform::{Gamut, RgbEncoding, RgbTransform, Transfer},
    render_backend::buffer::{BufferId, DmabufBufferHandle, DrmFormat, SurfaceRgbTransfer},
};
use std::{
    collections::HashMap,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SURFACES: usize = 8;
const DISABLED: [u32; 7] = [
    glow::BLEND,
    glow::SCISSOR_TEST,
    glow::DEPTH_TEST,
    glow::STENCIL_TEST,
    glow::CULL_FACE,
    glow::RASTERIZER_DISCARD,
    glow::DITHER,
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    id: BufferId,
    generation: u64,
    commit: u64,
    transfer: SurfaceRgbTransfer,
    source: glow::Texture,
    size: (u32, u32),
    preserve_alpha: bool,
}
impl Key {
    fn new(surface: &RenderableSurface, source: glow::Texture) -> Self {
        let size = surface.buffer_size();
        Self {
            id: surface.buffer_id(),
            generation: surface.generation,
            commit: surface.commit_sequence.0,
            transfer: surface.buffer.rgb_transfer(),
            source,
            size: (size.width, size.height),
            preserve_alpha: surface.buffer.shm_format() == Some(DrmFormat::Argb8888)
                || surface
                    .dmabuf_handle()
                    .is_some_and(|h| h.format() == DrmFormat::Argb8888),
        }
    }
}

// Linux DMA_BUF_IOCTL_{EXPORT,IMPORT}_SYNC_FILE; only a single
// validated plane is admitted here. Do not assume a descriptor is a
// DMA-BUF just because the layout passes structural validation.
#[repr(C)]
struct DmabufSyncFile {
    flags: u32,
    fd: i32,
}
const EXPORT_READ: libc::c_ulong = (3 << 30) | (8 << 16) | (98 << 8) | 2;
const IMPORT_READ: libc::c_ulong = (1 << 30) | (8 << 16) | (98 << 8) | 3;

fn export_reader_acquire(fd: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    let mut arg = DmabufSyncFile { flags: 1, fd: -1 };
    if unsafe { libc::ioctl(fd.as_raw_fd(), EXPORT_READ, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if arg.fd < 0 {
        return Err(io::Error::other("invalid RGB acquire fence"));
    }
    let fence = unsafe { OwnedFd::from_raw_fd(arg.fd) };
    let mut poll = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let status = unsafe { libc::poll(&mut poll, 1, 0) };
    if status < 0 {
        return Err(io::Error::last_os_error());
    }
    if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::Error::other("RGB producer acquire fence failed"));
    }
    Ok(fence)
}
fn import_reader_completion(fd: BorrowedFd<'_>, fence: BorrowedFd<'_>) -> io::Result<()> {
    let mut arg = DmabufSyncFile {
        flags: 1,
        fd: fence.as_raw_fd(),
    };
    if unsafe { libc::ioctl(fd.as_raw_fd(), IMPORT_READ, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Scoped evidence for one buffer ownership and one EGL domain.
#[derive(Clone)]
pub(super) struct QualifiedRgbSource {
    handle: DmabufBufferHandle,
    context: egl::Context,
    display: egl::Display,
}
impl QualifiedRgbSource {
    fn matches(
        &self,
        egl: &EglInstance,
        display: egl::Display,
        handle: &DmabufBufferHandle,
    ) -> bool {
        self.display == display
            && egl.get_current_display() == Some(display)
            && egl.get_current_context() == Some(self.context)
            && self.handle.same_owned_layout(handle)
    }
}

/// Locations and the two supported transforms are immutable for the
/// lifetime of this private GL program. Never query uniform names on
/// the conversion path or reconstruct a gamut matrix per frame.
struct RgbUniforms {
    source: glow::UniformLocation,
    preserve_alpha: glow::UniformLocation,
    decode: glow::UniformLocation,
    encode: glow::UniformLocation,
    identity: glow::UniformLocation,
    rows: [glow::UniformLocation; 3],
}
impl RgbUniforms {
    fn discover(gl: &glow::Context, program: glow::Program) -> RendererResult<Self> {
        let loc = |name| {
            unsafe { gl.get_uniform_location(program, name) }
                .ok_or_else(|| io::Error::other(format!("missing RGB uniform {name}")))
        };
        Ok(Self {
            source: loc("u_source")?,
            preserve_alpha: loc("u_preserve_alpha")?,
            decode: loc("u_decode")?,
            encode: loc("u_encode")?,
            identity: loc("u_identity")?,
            rows: [loc("u_row0")?, loc("u_row1")?, loc("u_row2")?],
        })
    }
}
fn precomputed_transform(transfer: Transfer) -> RendererResult<GlesRgbTransform> {
    let encode = |transfer| RgbEncoding {
        gamut: Gamut::Srgb,
        transfer,
        peak_nits: 100.,
    };
    let reference = RgbTransform::new(encode(transfer), encode(Transfer::Srgb))
        .map_err(|_| io::Error::other("RGB transform unavailable"))?;
    GlesRgbTransform::new(&reference)
        .ok_or_else(|| io::Error::other("RGB shader transform unavailable").into())
}

struct Entry {
    key: Key,
    texture: glow::Texture,
    bytes: u64,
}
pub(super) struct RgbColorStore {
    program: glow::Program,
    uniforms: RgbUniforms,
    transforms: [GlesRgbTransform; 2],
    applied: Option<(SurfaceRgbTransfer, bool)>,
    vao: glow::VertexArray,
    fbo: glow::Framebuffer,
    entries: HashMap<u32, Entry>,
    bytes: u64,
    fences: Option<NativeFenceFunctions>,
    qualified_sources: smallvec::SmallVec<[QualifiedRgbSource; 2]>,
}
impl RgbColorStore {
    pub(super) fn new(gl: &glow::Context) -> RendererResult<Self> {
        let vertex = "#version 300 es\nvoid main(){vec2 p=vec2(float((gl_VertexID<<1)&2),float(gl_VertexID&2));gl_Position=vec4(p*2.0-1.0,0.0,1.0);}";
        let fragment = format!(
            "#version 300 es\nprecision highp float;precision highp int;uniform highp sampler2D u_source;uniform highp int u_preserve_alpha;out vec4 result;\n{OPAQUE_RGB_GLSL}\nvoid main(){{vec4 src=texelFetch(u_source,ivec2(gl_FragCoord.xy),0);result=u_preserve_alpha!=0?typhon_premultiplied_rgb_transform(src):vec4(typhon_opaque_rgb_transform(src.rgb),1.0);}}"
        );
        let transforms = [
            precomputed_transform(Transfer::Linear)?,
            precomputed_transform(Transfer::Gamma22)?,
        ];
        let program =
            crate::egl_renderer::program::create_program_from_sources(gl, vertex, &fragment)?;
        let uniforms = match RgbUniforms::discover(gl, program) {
            Ok(uniforms) => uniforms,
            Err(error) => {
                unsafe {
                    gl.delete_program(program);
                }
                retire(Class::ShaderProgram, None);
                return Err(error);
            }
        };
        unsafe {
            let vao = match gl.create_vertex_array() {
                Ok(v) => v,
                Err(e) => {
                    gl.delete_program(program);
                    retire(Class::ShaderProgram, None);
                    return Err(io::Error::other(e).into());
                }
            };
            let fbo = match gl.create_framebuffer() {
                Ok(v) => v,
                Err(e) => {
                    gl.delete_vertex_array(vao);
                    gl.delete_program(program);
                    retire(Class::ShaderProgram, None);
                    return Err(io::Error::other(e).into());
                }
            };
            alloc(Class::VertexArrayObject, None);
            alloc(Class::FramebufferObject, None);
            Ok(Self {
                program,
                uniforms,
                transforms,
                applied: None,
                vao,
                fbo,
                entries: HashMap::new(),
                bytes: 0,
                fences: None,
                qualified_sources: smallvec::SmallVec::new(),
            })
        }
    }
    pub(super) fn texture(&self, id: u32) -> Option<glow::Texture> {
        self.entries.get(&id).map(|e| e.texture)
    }
    pub(super) fn remove(&mut self, gl: &glow::Context, id: u32) {
        if let Some(e) = self.entries.remove(&id) {
            unsafe {
                gl.delete_texture(e.texture);
            }
            self.bytes -= e.bytes;
            retire(Class::EffectTextureBacking, Some(e.bytes));
            retire(Class::GlTextureObject, None);
        }
    }
    pub(super) fn retain<'a>(
        &mut self,
        gl: &glow::Context,
        surfaces: impl Iterator<Item = &'a RenderableSurface> + Clone,
    ) {
        let stale: smallvec::SmallVec<[u32; 8]> = self
            .entries
            .keys()
            .copied()
            .filter(|id| {
                !surfaces
                    .clone()
                    .any(|s| s.surface_id == *id && !s.buffer.rgb_transfer().is_identity())
            })
            .collect();
        for id in stale {
            self.remove(gl, id);
        }
        self.qualified_sources.retain(|proof| {
            surfaces.clone().any(|surface| {
                !surface.buffer.rgb_transfer().is_identity()
                    && surface
                        .dmabuf_handle()
                        .is_some_and(|handle| proof.handle.same_owned_layout(handle))
            })
        });
    }
    pub(super) fn destroy(mut self, gl: &glow::Context) {
        while let Some(id) = self.entries.keys().next().copied() {
            self.remove(gl, id);
        }
        unsafe {
            gl.delete_framebuffer(self.fbo);
            gl.delete_vertex_array(self.vao);
            gl.delete_program(self.program);
        }
        retire(Class::FramebufferObject, None);
        retire(Class::ShaderProgram, None);
        retire(Class::VertexArrayObject, None);
    }

    /// Called only after the exact owned allocation has passed the
    /// explicit RGB readback qualification. No automatic admission from
    /// EGL format advertisement. Keep the registry bounded.
    #[cfg(test)]
    pub(in crate::egl_renderer) fn record_qualified_source(
        &mut self,
        egl: &EglInstance,
        display: egl::Display,
        handle: &DmabufBufferHandle,
    ) -> RendererResult<()> {
        if !handle.rgb_transfer_candidate() || egl.get_current_display() != Some(display) {
            return Err(io::Error::other("invalid scoped RGB qualification").into());
        }
        let context = egl
            .get_current_context()
            .ok_or_else(|| io::Error::other("RGB qualification requires current context"))?;
        if self
            .qualified_sources
            .iter()
            .any(|proof| proof.matches(egl, display, handle))
        {
            return Ok(());
        }
        if self.qualified_sources.len() >= MAX_SURFACES {
            return Err(io::Error::other("RGB qualification capacity exceeded").into());
        }
        self.qualified_sources.push(QualifiedRgbSource {
            handle: handle.clone(),
            context,
            display,
        });
        Ok(())
    }

    pub(super) fn admits_dmabuf(
        &self,
        egl: &EglInstance,
        display: egl::Display,
        handle: &DmabufBufferHandle,
    ) -> bool {
        handle.rgb_transfer_candidate()
            && self
                .qualified_sources
                .iter()
                .any(|proof| proof.matches(egl, display, handle))
    }

    /// The transaction scheduler has already admitted explicit Wayland
    /// acquire points. Bridge implicit reservation fences on every actual
    /// new read, and publish completion before returning the converted
    /// texture. Cache hits perform neither synchronization ioctl.
    pub(super) fn prepare_dmabuf(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
        source: glow::Texture,
        handle: &DmabufBufferHandle,
        authoritative: bool,
    ) -> RendererResult<()> {
        if !self.admits_dmabuf(egl, display, handle) || surface.buffer.rgb_transfer().is_identity()
        {
            return Err(io::Error::other("RGB DMA-BUF layout not admitted").into());
        }
        if authoritative
            && self
                .entries
                .get(&surface.surface_id)
                .is_some_and(|entry| entry.key == Key::new(surface, source))
        {
            return Ok(());
        }
        let functions = match self.fences {
            Some(f) => f,
            None => {
                let f = NativeFenceFunctions::load(egl, display)?;
                self.fences = Some(f);
                f
            }
        };
        let fd = handle.planes()[0].fd();
        wait_native_acquire(egl, display, export_reader_acquire(fd)?)?;
        let draw = self.prepare(gl, surface, source, false);
        // A draw failure can occur after GL has enqueued the source read.
        // Always settle it, even when no converted texture is published.
        let completion = NativeRenderFence::export_submission_fd(egl, display, gl, functions)
            .and_then(|fence| import_reader_completion(fd, fence.as_fd()).map_err(Into::into));
        if completion.is_err() {
            // Exceptional recovery only. Ordinary composition release
            // ownership still remains with the calling frame.
            unsafe {
                gl.finish();
            }
            self.remove(gl, surface.surface_id);
            completion?;
        }
        if draw.is_err() {
            self.remove(gl, surface.surface_id);
        }
        draw
    }

    pub(super) fn prepare(
        &mut self,
        gl: &glow::Context,
        surface: &RenderableSurface,
        source: glow::Texture,
        authoritative: bool,
    ) -> RendererResult<()> {
        let transfer = surface.buffer.rgb_transfer();
        if transfer.is_identity() {
            self.remove(gl, surface.surface_id);
            return Ok(());
        }
        let size = surface.buffer_size();
        let key = Key::new(surface, source);
        if authoritative
            && self
                .entries
                .get(&surface.surface_id)
                .is_some_and(|e| e.key == key)
        {
            return Ok(());
        }
        let bytes = u64::from(size.width)
            .checked_mul(u64::from(size.height))
            .and_then(|v| v.checked_mul(4))
            .filter(|v| *v > 0 && *v <= MAX_BYTES)
            .ok_or_else(|| io::Error::other("RGB conversion extent exceeds budget"))?;
        let reusable = self
            .entries
            .get(&surface.surface_id)
            .filter(|e| e.key.size == key.size && e.key.preserve_alpha == key.preserve_alpha)
            .map(|e| e.texture);
        if reusable.is_none() {
            self.remove(gl, surface.surface_id);
            if self.entries.len() >= MAX_SURFACES || self.bytes + bytes > MAX_BYTES {
                return Err(io::Error::other("RGB conversion cache capacity exceeded").into());
            }
        }
        let state = self.transforms[match transfer {
            SurfaceRgbTransfer::Linear => 0,
            SurfaceRgbTransfer::Gamma22 => 1,
            SurfaceRgbTransfer::Srgb => unreachable!("identity handled before conversion"),
        }];
        let uniform_key = (transfer, key.preserve_alpha);
        let update_uniforms = self.applied != Some(uniform_key);
        let width = i32::try_from(size.width)?;
        let height = i32::try_from(size.height)?;
        unsafe {
            let old_fbo = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
            let old_program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            let old_vao = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
            let old_active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            let mask = gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK);
            let enabled = DISABLED.map(|cap| gl.is_enabled(cap));
            gl.active_texture(glow::TEXTURE0);
            let old_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let texture = match reusable {
                Some(t) => t,
                None => match gl.create_texture() {
                    Ok(t) => t,
                    Err(e) => {
                        gl.active_texture(old_active);
                        return Err(io::Error::other(e).into());
                    }
                },
            };
            let result = (|| -> RendererResult<()> {
                if reusable.is_none() {
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    // RGB10_A2 would reduce 256 alpha codes to four.
                    // RGBA8 preserves the source alpha exactly, without
                    // increasing backing bytes or requiring float FBOs.
                    let format = if key.preserve_alpha {
                        glow::RGBA8
                    } else {
                        glow::RGB10_A2
                    };
                    gl.tex_storage_2d(glow::TEXTURE_2D, 1, format, width, height);
                    for (p, v) in [
                        (glow::TEXTURE_MIN_FILTER, glow::NEAREST),
                        (glow::TEXTURE_MAG_FILTER, glow::NEAREST),
                        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                    ] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, p, v as i32);
                    }
                }
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.fbo));
                gl.framebuffer_texture_2d(
                    glow::DRAW_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                if gl.check_framebuffer_status(glow::DRAW_FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                {
                    return Err(io::Error::other("RGB conversion framebuffer incomplete").into());
                }
                for cap in DISABLED {
                    gl.disable(cap);
                }
                gl.color_mask(true, true, true, true);
                gl.viewport(0, 0, width, height);
                gl.use_program(Some(self.program));
                gl.bind_vertex_array(Some(self.vao));
                gl.bind_texture(glow::TEXTURE_2D, Some(source));
                if update_uniforms {
                    let u = &self.uniforms;
                    gl.uniform_1_i32(Some(&u.source), 0);
                    gl.uniform_1_i32(Some(&u.preserve_alpha), i32::from(key.preserve_alpha));
                    gl.uniform_1_i32(Some(&u.decode), state.decode);
                    gl.uniform_1_i32(Some(&u.encode), state.encode);
                    gl.uniform_1_i32(Some(&u.identity), i32::from(state.identity));
                    for (loc, row) in u.rows.iter().zip(&state.rows) {
                        gl.uniform_3_f32_slice(Some(loc), row);
                    }
                }
                gl.draw_arrays(glow::TRIANGLES, 0, 3);
                let error = gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(
                        io::Error::other(format!("RGB conversion GL error {error:#x}")).into(),
                    );
                }
                Ok(())
            })();
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_fbo);
            gl.use_program(old_program);
            gl.bind_vertex_array(old_vao);
            gl.bind_texture(glow::TEXTURE_2D, old_tex);
            gl.active_texture(old_active);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
            gl.color_mask(mask[0], mask[1], mask[2], mask[3]);
            for (cap, on) in DISABLED.into_iter().zip(enabled) {
                if on {
                    gl.enable(cap);
                } else {
                    gl.disable(cap);
                }
            }
            if let Err(error) = result {
                // A partially applied uniform update is not reusable.
                self.applied = None;
                if reusable.is_none() {
                    gl.delete_texture(texture);
                } else {
                    self.remove(gl, surface.surface_id);
                }
                return Err(error);
            }
            self.applied = Some(uniform_key);
            if reusable.is_none() {
                self.bytes += bytes;
                alloc(Class::EffectTextureBacking, Some(bytes));
                alloc(Class::GlTextureObject, None);
            }
            self.entries.insert(
                surface.surface_id,
                Entry {
                    key,
                    texture,
                    bytes,
                },
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "GPU timing diagnostic, not a CI performance assertion"]
    fn rgb_prepass_cost_benchmark() {
        use crate::egl_renderer::tests::GlesEffectTestHarness;
        use oblivion_one::{
            compositor::RenderableSurfaceDamage,
            render_backend::buffer::{BufferSize, CommittedSurfaceBuffer},
        };
        use std::time::Instant;
        let h = GlesEffectTestHarness::new(2, 2);
        let gl = &h.gl;
        let mut store = RgbColorStore::new(gl).unwrap();
        let mut surface = RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id: 7,
            x: 0,
            y: 0,
            width: 2,
            height: 2,
            placement: oblivion_one::compositor::SurfacePlacement::root(),
            render_backend: oblivion_one::compositor::SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 2,
            commit_sequence: oblivion_one::compositor::SurfaceCommitSequence::initial(),
            buffer: CommittedSurfaceBuffer::shm_snapshot(
                oblivion_one::render_backend::buffer::BufferIdAllocator::default()
                    .allocate()
                    .unwrap(),
                BufferSize::new(2, 2).unwrap(),
                vec![0xff000000; 4],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
            opaque_region: oblivion_one::compositor::SurfaceOpaqueRegion::None,
            damage: RenderableSurfaceDamage::Full,
        };
        eprintln!("RGB prepass GPU: {}", unsafe {
            gl.get_parameter_string(glow::RENDERER)
        });
        for (w, height) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
            let size = BufferSize::new(w, height).unwrap();
            surface.width = w;
            surface.height = height;
            surface.buffer = CommittedSurfaceBuffer::shm_snapshot_with_format(
                surface.buffer_identity().clone(),
                size,
                vec![0xff4080c0; (w * height) as usize],
                DrmFormat::Xrgb8888,
            );
            assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
            let source = unsafe {
                let t = gl.create_texture().unwrap();
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w as i32, height as i32);
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::NEAREST as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::NEAREST as i32,
                );
                let bytes = vec![128u8; (w * height * 4) as usize];
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w as i32,
                    height as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&bytes)),
                );
                t
            };
            store.prepare(gl, &surface, source, true).unwrap();
            for _ in 0..8 {
                store.prepare(gl, &surface, source, false).unwrap();
            }
            unsafe {
                gl.finish();
            }
            let mut hit = Vec::new();
            for _ in 0..12 {
                let start = Instant::now();
                for _ in 0..10000 {
                    store.prepare(gl, &surface, source, true).unwrap();
                }
                hit.push(start.elapsed().as_nanos() as f64 / 10000.);
            }
            let mut miss = Vec::new();
            let mut submit = Vec::new();
            for _ in 0..20 {
                let start = Instant::now();
                store.prepare(gl, &surface, source, false).unwrap();
                submit.push(start.elapsed().as_secs_f64() * 1000.);
                unsafe {
                    gl.finish();
                }
                miss.push(start.elapsed().as_secs_f64() * 1000.);
            }
            let median = |v: &mut Vec<f64>| {
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            eprintln!(
                "RGB prepass {w}x{height}: cache median {:.1} ns; full CPU submit median {:.4} ms; full submit+finish median {:.4} ms; backing {} bytes",
                median(&mut hit),
                median(&mut submit),
                median(&mut miss),
                store.bytes
            );
            store.remove(gl, surface.surface_id);
            unsafe {
                gl.delete_texture(source);
            }
        }
        store.destroy(gl);
    }

    #[test]
    fn rgb_dmabuf_sync_rejects_non_dmabuf_descriptor() {
        let f = std::fs::File::open("/dev/null").unwrap();
        assert!(export_reader_acquire(f.as_fd()).is_err());
        assert!(import_reader_completion(f.as_fd(), f.as_fd()).is_err());
    }
}
