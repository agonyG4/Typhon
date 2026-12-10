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
    compositor::{
        RenderableSurface, RenderableSurfaceDamage, SurfaceDamageRect, SurfaceResourceSyncState,
    },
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
    surface_id: u32,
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
            surface_id: surface.surface_id,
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
    fn matches_surface(self, surface: &RenderableSurface) -> bool {
        self == Self::new(surface, self.source)
    }
    fn same_conversion(self, next: Self) -> bool {
        self.surface_id == next.surface_id
            && self.id == next.id
            && self.transfer == next.transfer
            && self.source == next.source
            && self.size == next.size
            && self.preserve_alpha == next.preserve_alpha
    }
}

/// A surface ID is the draw-layer lookup key, not a content identity.
pub(super) fn same_rgb_snapshot(a: &RenderableSurface, b: &RenderableSurface) -> bool {
    a.surface_id == b.surface_id
        && a.buffer_id() == b.buffer_id()
        && a.generation == b.generation
        && a.commit_sequence == b.commit_sequence
        && a.buffer.rgb_transfer() == b.buffer.rgb_transfer()
        && a.buffer_size() == b.buffer_size()
        && a.buffer.shm_format() == b.buffer.shm_format()
        && match (a.dmabuf_handle(), b.dmabuf_handle()) {
            (Some(a), Some(b)) => a.same_owned_layout(b),
            (None, None) => true,
            _ => false,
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
    snapshot: Option<Key>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum ConversionDamage {
    Full,
    Empty,
    Rect(SurfaceDamageRect),
    Regions(smallvec::SmallVec<[SurfaceDamageRect; 4]>),
}
fn rect_area(r: SurfaceDamageRect) -> u64 {
    u64::from(r.width) * u64::from(r.height)
}
fn rect_union(a: SurfaceDamageRect, b: SurfaceDamageRect) -> SurfaceDamageRect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    SurfaceDamageRect {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    }
}

/// Bounded, allocation-free region planner. The extra-draw penalty is
/// deliberately a heuristic, not a calibrated hardware timing model.
fn plan_conversion_regions(rects: &[SurfaceDamageRect], size: (u32, u32)) -> ConversionDamage {
    if rects.len() > 32 {
        return ConversionDamage::Full;
    }
    let (w, h) = size;
    let full = u64::from(w) * u64::from(h);
    let penalty = (full / 64).clamp(1, 32768);
    let mut regions = smallvec::SmallVec::<[SurfaceDamageRect; 5]>::new();
    for r in rects {
        let right = r.x.saturating_add(r.width).min(w);
        let bottom = r.y.saturating_add(r.height).min(h);
        if right <= r.x || bottom <= r.y {
            continue;
        }
        regions.push(SurfaceDamageRect {
            x: r.x,
            y: r.y,
            width: right - r.x,
            height: bottom - r.y,
        });
        loop {
            let mut best = None;
            for i in 0..regions.len() {
                for j in i + 1..regions.len() {
                    let union = rect_union(regions[i], regions[j]);
                    let cost = i128::from(rect_area(union))
                        - i128::from(rect_area(regions[i]))
                        - i128::from(rect_area(regions[j]));
                    if best.is_none_or(|(prior, _, _, _)| cost < prior) {
                        best = Some((cost, i, j, union));
                    }
                }
            }
            let Some((cost, i, j, union)) = best else {
                break;
            };
            if regions.len() <= 4 && cost > i128::from(penalty) {
                break;
            }
            regions[i] = union;
            regions.remove(j);
        }
    }
    if regions.is_empty() {
        return ConversionDamage::Empty;
    }
    let cost = regions
        .iter()
        .copied()
        .map(rect_area)
        .fold(0u64, u64::saturating_add)
        .saturating_add(penalty.saturating_mul(regions.len().saturating_sub(1) as u64));
    let bound = regions.iter().copied().reduce(rect_union).unwrap();
    if rect_area(bound) <= cost {
        if rect_area(bound) > full / 2 {
            ConversionDamage::Full
        } else {
            ConversionDamage::Rect(bound)
        }
    } else if cost > full / 2 {
        ConversionDamage::Full
    } else {
        ConversionDamage::Regions(regions.into_iter().collect())
    }
}

fn conversion_damage(
    entry: Option<&Entry>,
    key: Key,
    surface: &RenderableSurface,
    sync: Option<SurfaceResourceSyncState>,
) -> ConversionDamage {
    let Some((entry, sync)) = entry.zip(sync) else {
        return ConversionDamage::Full;
    };
    if !sync.authoritative
        || sync.surface_id != key.surface_id
        || surface.cpu_pixels().is_none()
        || !entry.key.same_conversion(key)
        || !entry
            .journal_commit
            .zip(sync.complete_since)
            .is_some_and(|(old, floor)| floor.0 <= old && old < sync.current_commit.0)
    {
        return ConversionDamage::Full;
    }
    match &surface.damage {
        RenderableSurfaceDamage::Empty => ConversionDamage::Empty,
        RenderableSurfaceDamage::Partial(rects) => plan_conversion_regions(rects, key.size),
        _ => ConversionDamage::Full,
    }
}

struct Entry {
    key: Key,
    texture: glow::Texture,
    bytes: u64,
    journal_commit: Option<u64>,
    valid: bool,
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
        self.entries.get(&id).filter(|e| e.valid).map(|e| e.texture)
    }
    /// Some(None) means a conversion is known but invalid: do not silently
    /// substitute the unconverted source after a failed refresh.
    pub(super) fn lookup(&self, id: u32) -> Option<Option<glow::Texture>> {
        self.entries.get(&id).map(|e| e.valid.then_some(e.texture))
    }
    pub(super) fn invalidate(&mut self, id: u32) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.valid = false;
            entry.journal_commit = None;
        }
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
        // At most MAX_SURFACES entries. In one scene walk record both
        // liveness and exact snapshot matches; do not scan the scene
        // twice for every cache entry. Invalid entries stay invalid
        // until a successful conversion.
        let mut live: smallvec::SmallVec<[(u32, bool); MAX_SURFACES]> =
            self.entries.keys().map(|id| (*id, false)).collect();
        let mut present = 0u16;
        if !live.is_empty() {
            for surface in surfaces
                .clone()
                .filter(|s| !s.buffer.rgb_transfer().is_identity())
            {
                if let Some(index) = live.iter().position(|(id, _)| *id == surface.surface_id) {
                    present |= 1u16 << index;
                    live[index].1 |= self
                        .entries
                        .get(&surface.surface_id)
                        .is_some_and(|entry| entry.key.matches_surface(surface));
                }
            }
            for (index, (id, exact)) in live.into_iter().enumerate() {
                if present & (1u16 << index) == 0 {
                    self.remove(gl, id);
                } else if !exact {
                    // Hide the stale draw result but retain the successfully
                    // converted journal baseline. Admission checks decide
                    // whether it can be used for a partial refresh.
                    if let Some(entry) = self.entries.get_mut(&id) {
                        entry.valid = false;
                    }
                }
            }
        }
        self.qualified_sources.retain(|proof| {
            surfaces.clone().any(|surface| {
                !surface.buffer.rgb_transfer().is_identity()
                    && surface
                        .dmabuf_handle()
                        .is_some_and(|handle| proof.handle.same_owned_layout(handle))
                    && proof
                        .snapshot
                        .is_none_or(|key| key.matches_surface(surface))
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
    pub(super) fn record_qualified_source(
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
            .any(|proof| proof.snapshot.is_none() && proof.matches(egl, display, handle))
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
            snapshot: None,
        });
        Ok(())
    }

    pub(super) fn admits_dmabuf(
        &self,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
        source: Option<glow::Texture>,
    ) -> bool {
        let Some(handle) = surface.dmabuf_handle() else {
            return false;
        };
        handle.rgb_transfer_candidate()
            && self.qualified_sources.iter().any(|proof| {
                proof.matches(egl, display, handle)
                    && proof.snapshot.is_none_or(|key| {
                        key.matches_surface(surface)
                            && source.is_none_or(|texture| key.source == texture)
                    })
            })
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
        journal_commit: Option<u64>,
    ) -> RendererResult<()> {
        if !self.admits_dmabuf(egl, display, surface, Some(source))
            || surface.buffer.rgb_transfer().is_identity()
        {
            self.invalidate(surface.surface_id);
            return Err(io::Error::other("RGB DMA-BUF layout not admitted").into());
        }
        if journal_commit.is_some()
            && self.entries.get(&surface.surface_id).is_some_and(|entry| {
                entry.valid
                    && entry.key == Key::new(surface, source)
                    && entry.journal_commit == journal_commit
            })
        {
            return Ok(());
        }
        self.convert_dmabuf(gl, egl, display, surface, source, handle, journal_commit)
    }

    fn convert_dmabuf(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
        source: glow::Texture,
        handle: &DmabufBufferHandle,
        journal_commit: Option<u64>,
    ) -> RendererResult<()> {
        self.invalidate(surface.surface_id);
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
        let draw = self.prepare(gl, surface, source, journal_commit);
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

    /// Explicit reference-based, non-destructive qualification. The
    /// reference must come from a trusted producer independently of EGL.
    /// The caller owns the buffer read interval (no concurrent writes).
    /// Not a general-purpose way to qualify arbitrary Wayland buffers.
    #[cfg(test)]
    pub(super) fn qualify_external_snapshot(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &RenderableSurface,
        source: glow::Texture,
        expected: &[u8],
    ) -> RendererResult<()> {
        let handle = surface
            .dmabuf_handle()
            .ok_or_else(|| io::Error::other("RGB external source missing"))?;
        let size = handle.size();
        if !handle.rgb_transfer_candidate()
            || handle.format() != DrmFormat::Argb8888
            || surface.buffer.rgb_transfer().is_identity()
            || size.width > 512
            || size.height > 512
            || expected.len() != size.width as usize * size.height as usize * 4
            || egl.get_current_display() != Some(display)
        {
            return Err(io::Error::other("external RGB reference outside contract").into());
        }
        let context = egl
            .get_current_context()
            .ok_or_else(|| io::Error::other("external RGB context missing"))?;
        let key = Key::new(surface, source);
        self.qualified_sources
            .retain(|proof| proof.snapshot != Some(key));
        if self.qualified_sources.len() >= MAX_SURFACES {
            return Err(io::Error::other("RGB proof capacity exceeded").into());
        }
        let result = (|| -> RendererResult<()> {
            self.convert_dmabuf(gl, egl, display, surface, source, handle, None)?;
            let texture = self
                .texture(surface.surface_id)
                .ok_or_else(|| io::Error::other("external RGB texture missing"))?;
            let mut pixels = vec![0; expected.len()];
            unsafe {
                let old_read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
                let pack = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
                let params = [
                    glow::PACK_ALIGNMENT,
                    glow::PACK_ROW_LENGTH,
                    glow::PACK_SKIP_ROWS,
                    glow::PACK_SKIP_PIXELS,
                ];
                let previous = params.map(|p| gl.get_parameter_i32(p));
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fbo));
                gl.framebuffer_texture_2d(
                    glow::READ_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                let result = if gl.check_framebuffer_status(glow::READ_FRAMEBUFFER)
                    == glow::FRAMEBUFFER_COMPLETE
                {
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    for (param, value) in params.into_iter().zip([1, 0, 0, 0]) {
                        gl.pixel_store_i32(param, value);
                    }
                    gl.read_pixels(
                        0,
                        0,
                        size.width as i32,
                        size.height as i32,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut pixels)),
                    );
                    if gl.get_error() == glow::NO_ERROR {
                        Ok(())
                    } else {
                        Err(io::Error::other("external RGB readback error"))
                    }
                } else {
                    Err(io::Error::other(
                        "external RGB readback framebuffer incomplete",
                    ))
                };
                gl.framebuffer_texture_2d(
                    glow::READ_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    None,
                    0,
                );
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, old_read);
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, pack);
                for (param, value) in params.into_iter().zip(previous) {
                    gl.pixel_store_i32(param, value);
                }
                result?;
            }
            if pixels
                .chunks_exact(4)
                .zip(expected.chunks_exact(4))
                .any(|(p, w)| p[3] != w[3] || (0..3).any(|c| p[c].abs_diff(w[c]) > 1))
            {
                return Err(io::Error::other("external RGB reference mismatch").into());
            }
            Ok(())
        })();
        if result.is_err() {
            self.remove(gl, surface.surface_id);
            return result;
        }
        self.qualified_sources.push(QualifiedRgbSource {
            handle: handle.clone(),
            context,
            display,
            snapshot: Some(key),
        });
        Ok(())
    }

    pub(super) fn prepare(
        &mut self,
        gl: &glow::Context,
        surface: &RenderableSurface,
        source: glow::Texture,
        journal_commit: Option<u64>,
    ) -> RendererResult<()> {
        self.prepare_with_damage(gl, surface, source, journal_commit, None)
    }

    pub(super) fn prepare_shm(
        &mut self,
        gl: &glow::Context,
        surface: &RenderableSurface,
        source: glow::Texture,
        sync: SurfaceResourceSyncState,
        allow_partial: bool,
    ) -> RendererResult<()> {
        if !allow_partial {
            // Source recreation can recycle the same numeric GL texture
            // name. Never permit an exact-key hit without source continuity.
            self.invalidate(surface.surface_id);
        }
        self.prepare_with_damage(
            gl,
            surface,
            source,
            sync.authoritative.then_some(sync.current_commit.0),
            allow_partial.then_some(sync),
        )
    }

    fn prepare_with_damage(
        &mut self,
        gl: &glow::Context,
        surface: &RenderableSurface,
        source: glow::Texture,
        journal_commit: Option<u64>,
        sync: Option<SurfaceResourceSyncState>,
    ) -> RendererResult<()> {
        let transfer = surface.buffer.rgb_transfer();
        if transfer.is_identity() {
            self.remove(gl, surface.surface_id);
            return Ok(());
        }
        let size = surface.buffer_size();
        let key = Key::new(surface, source);
        if journal_commit.is_some()
            && self
                .entries
                .get(&surface.surface_id)
                .is_some_and(|e| e.valid && e.key == key && e.journal_commit == journal_commit)
        {
            return Ok(());
        }
        let damage = conversion_damage(self.entries.get(&surface.surface_id), key, surface, sync);
        if damage == ConversionDamage::Empty {
            let error = unsafe { gl.get_error() };
            if error != glow::NO_ERROR {
                self.invalidate(surface.surface_id);
                return Err(
                    io::Error::other(format!("RGB empty update GL error {error:#x}")).into(),
                );
            }
            let entry = self
                .entries
                .get_mut(&surface.surface_id)
                .expect("damage baseline");
            entry.key = key;
            entry.journal_commit = journal_commit;
            entry.valid = true;
            return Ok(());
        }
        self.invalidate(surface.surface_id);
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
            let partial = match &damage {
                ConversionDamage::Rect(rect) => std::slice::from_ref(rect),
                ConversionDamage::Regions(rects) => rects.as_slice(),
                _ => &[],
            };
            let mut old_scissor = [0; 4];
            if !partial.is_empty() {
                gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut old_scissor);
            }

            let active_changed = old_active != glow::TEXTURE0;
            if active_changed {
                gl.active_texture(glow::TEXTURE0);
            }
            let old_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let old_sampler = gl.get_parameter_sampler(glow::SAMPLER_BINDING);
            let texture = match reusable {
                Some(t) => t,
                None => match gl.create_texture() {
                    Ok(t) => t,
                    Err(e) => {
                        if active_changed {
                            gl.active_texture(old_active);
                        }
                        return Err(io::Error::other(e).into());
                    }
                },
            };
            let target_viewport = [0, 0, width, height];
            let viewport_changed = viewport != target_viewport;
            let mask_changed = mask != [true; 4];
            let program_changed = old_program != Some(self.program);
            let vao_changed = old_vao != Some(self.vao);
            let sampler_changed = old_sampler.is_some();
            // Allocation binds the new texture even if the prior binding
            // already names the source. Restore that binding on every exit.
            let texture_changed = reusable.is_none() || old_tex != Some(source);
            let mut draw_state_applied = false;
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
                if old_fbo != Some(self.fbo) {
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.fbo));
                }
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
                draw_state_applied = true;
                for (cap, was_enabled) in DISABLED.into_iter().zip(enabled) {
                    if was_enabled {
                        gl.disable(cap);
                    }
                }
                if mask_changed {
                    gl.color_mask(true, true, true, true);
                }
                if viewport_changed {
                    gl.viewport(0, 0, width, height);
                }
                if program_changed {
                    gl.use_program(Some(self.program));
                }
                if vao_changed {
                    gl.bind_vertex_array(Some(self.vao));
                }
                if texture_changed {
                    gl.bind_texture(glow::TEXTURE_2D, Some(source));
                }
                if sampler_changed {
                    gl.bind_sampler(0, None);
                }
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
                if partial.is_empty() {
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                } else {
                    // The framebuffer and transform stay bound throughout.
                    // A repeated pixel is harmless: texelFetch is pointwise
                    // and blending is disabled.
                    gl.enable(glow::SCISSOR_TEST);
                    for rect in partial {
                        gl.scissor(
                            rect.x as i32,
                            rect.y as i32,
                            rect.width as i32,
                            rect.height as i32,
                        );
                        gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    }
                }
                let error = gl.get_error();
                if error != glow::NO_ERROR {
                    return Err(
                        io::Error::other(format!("RGB conversion GL error {error:#x}")).into(),
                    );
                }
                Ok(())
            })();
            // The closure always reaches the private draw FBO before
            // its first fallible check; no second bind is necessary.
            gl.framebuffer_texture_2d(
                glow::DRAW_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                None,
                0,
            );
            if old_fbo != Some(self.fbo) {
                gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_fbo);
            }
            if draw_state_applied {
                if !partial.is_empty() {
                    gl.disable(glow::SCISSOR_TEST);
                    gl.scissor(
                        old_scissor[0],
                        old_scissor[1],
                        old_scissor[2],
                        old_scissor[3],
                    );
                }
                if program_changed {
                    gl.use_program(old_program);
                }
                if vao_changed {
                    gl.bind_vertex_array(old_vao);
                }
                if sampler_changed {
                    gl.bind_sampler(0, old_sampler);
                }
                if viewport_changed {
                    gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
                }
                if mask_changed {
                    gl.color_mask(mask[0], mask[1], mask[2], mask[3]);
                }
                for (cap, was_enabled) in DISABLED.into_iter().zip(enabled) {
                    if was_enabled {
                        gl.enable(cap);
                    }
                }
            }
            if texture_changed {
                gl.bind_texture(glow::TEXTURE_2D, old_tex);
            }
            if active_changed {
                gl.active_texture(old_active);
            }
            if let Err(error) = result {
                // A partially applied uniform update is not reusable.
                self.applied = None;
                if reusable.is_none() {
                    gl.delete_texture(texture);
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
                    journal_commit,
                    valid: true,
                },
            );
        }
        Ok(())
    }
}

// The private qualification producer cannot accept an existing handle:
// it owns the allocation and every write to it. Evidence from this
// path is intentionally non-transferable to external/client buffers.
impl crate::egl_renderer::GlesSceneRenderer {
    pub(crate) fn allocate_qualified_private_rgb_source(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        device: &gbm::Device<OwnedFd>,
        size: oblivion_one::render_backend::buffer::BufferSize,
        modifier: oblivion_one::render_backend::buffer::DrmModifier,
    ) -> RendererResult<DmabufBufferHandle> {
        use oblivion_one::render_backend::buffer::{DmabufPlane, DmabufPlaneDescriptor};
        if size.width < 2
            || size.height < 2
            || size.width > 512
            || size.height > 512
            || modifier == oblivion_one::render_backend::buffer::DrmModifier::INVALID
            || egl.get_current_display() != Some(display)
            || egl.get_current_context().is_none()
        {
            return Err(io::Error::other(
                "private RGB qualification outside bounded current-domain contract",
            )
            .into());
        }
        let bo = [
            gbm::BufferObjectFlags::RENDERING,
            gbm::BufferObjectFlags::SCANOUT,
        ]
        .into_iter()
        .find_map(|flags| {
            device
                .create_buffer_object_with_modifiers2::<()>(
                    size.width,
                    size.height,
                    gbm::Format::Argb8888,
                    std::iter::once(gbm::Modifier::from(modifier.0)),
                    flags,
                )
                .ok()
        })
        .ok_or_else(|| io::Error::other("private RGB GBM allocation failed"))?;
        if bo.plane_count() != 1 || u64::from(bo.modifier()) != modifier.0 {
            return Err(io::Error::other("private RGB allocator changed layout").into());
        }
        let handle = DmabufBufferHandle::new(
            size,
            DrmFormat::Argb8888,
            vec![DmabufPlane::new(
                bo.fd_for_plane(0)?,
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: bo.offset(0),
                    stride: bo.stride_for_plane(0),
                    modifier,
                },
            )],
        )
        .map_err(|e| io::Error::other(format!("private RGB layout: {e:?}")))?;
        if !handle.rgb_transfer_candidate() {
            return Err(io::Error::other("private RGB layout rejected").into());
        }
        qualify_private_allocation(gl, egl, display, &handle)?;
        if self.resources.rgb_color.is_none() {
            self.resources.rgb_color = Some(Box::new(RgbColorStore::new(gl)?));
        }
        self.resources
            .rgb_color
            .as_mut()
            .unwrap()
            .record_qualified_source(egl, display, &handle)?;
        Ok(handle)
    }

    /// The opt-in startup diagnostic does not retain its scratch allocation.
    pub(crate) fn retire_private_rgb_qualification(
        &mut self,
        gl: &glow::Context,
        handle: &DmabufBufferHandle,
    ) {
        let empty = if let Some(store) = self.resources.rgb_color.as_mut() {
            store
                .qualified_sources
                .retain(|proof| !proof.handle.same_owned_layout(handle));
            store.qualified_sources.is_empty() && store.entries.is_empty()
        } else {
            false
        };
        if empty {
            if let Some(store) = self.resources.rgb_color.take() {
                store.destroy(gl);
            }
        }
    }
}

fn qualify_private_allocation(
    gl: &glow::Context,
    egl: &EglInstance,
    display: egl::Display,
    handle: &DmabufBufferHandle,
) -> RendererResult<()> {
    use crate::egl_renderer::screencopy_blit::DmabufRenderTarget;
    use oblivion_one::compositor::{
        RenderableSurfaceDamage, SurfaceCommitSequence, SurfaceOpaqueRegion, SurfacePlacement,
        SurfaceRenderBackend,
    };
    use oblivion_one::render_backend::buffer::{BufferIdAllocator, CommittedSurfaceBuffer};
    let size = handle.size();
    let (w, h) = (size.width as i32, size.height as i32);
    let functions = NativeFenceFunctions::load(egl, display)?;
    let importer = crate::egl_renderer::load_egl_image_target_texture_2d(egl)
        .ok_or_else(|| io::Error::other("private RGB import unavailable"))?;
    let mut surface = RenderableSurface {
        alpha_multiplier: u32::MAX,
        surface_id: 1,
        x: 0,
        y: 0,
        width: size.width,
        height: size.height,
        placement: SurfacePlacement::root(),
        render_backend: SurfaceRenderBackend::NativeWayland,
        render_placement: None,
        visual_clip: None,
        render_target_size: None,
        content_uv_extent: None,
        generation: 1,
        commit_sequence: SurfaceCommitSequence::initial(),
        buffer: CommittedSurfaceBuffer::dmabuf_handle(
            BufferIdAllocator::default()
                .allocate()
                .ok_or_else(|| io::Error::other("private RGB identity exhausted"))?,
            handle.clone(),
        ),
        viewport_source: None,
        viewport_destination: None,
        buffer_scale: 1,
        buffer_transform: wayland_server::protocol::wl_output::Transform::Normal,
        opaque_region: SurfaceOpaqueRegion::None,
        damage: RenderableSurfaceDamage::Full,
    };
    let mut store = RgbColorStore::new(gl)?;
    unsafe {
        let old_draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
        let old_read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
        let old_active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE) as u32;
        let old_pack = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
        let old_alignment = gl.get_parameter_i32(glow::PACK_ALIGNMENT);
        let old_row = gl.get_parameter_i32(glow::PACK_ROW_LENGTH);
        let old_skip_rows = gl.get_parameter_i32(glow::PACK_SKIP_ROWS);
        let old_skip_pixels = gl.get_parameter_i32(glow::PACK_SKIP_PIXELS);
        let mut clear = [0.; 4];
        gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut clear);
        let mut scissor = [0; 4];
        gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
        let mask = gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK);
        let enabled = DISABLED.map(|cap| gl.is_enabled(cap));
        gl.active_texture(glow::TEXTURE0);
        let old_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        let result = (|| -> RendererResult<()> {
            // Independently import producer and sampler views of the same
            // private allocation. No caller-provided memory is written.
            let producer = DmabufRenderTarget::import(egl, display, gl, importer, handle)?;
            let reader = match DmabufRenderTarget::import(egl, display, gl, importer, handle) {
                Ok(v) => v,
                Err(e) => {
                    producer.destroy(gl, egl, display);
                    return Err(e.into());
                }
            };
            let run = (|| -> RendererResult<()> {
                gl.bind_texture(glow::TEXTURE_2D, Some(reader.texture()));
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
                let colors = [
                    [64u8, 32, 16, 128],
                    [1, 0, 1, 1],
                    [192, 64, 96, 255],
                    [0, 0, 0, 0],
                ];
                let regions = [
                    (0, 0, w / 2, h / 2),
                    (w / 2, 0, w - w / 2, h / 2),
                    (0, h / 2, w / 2, h - h / 2),
                    (w / 2, h / 2, w - w / 2, h - h / 2),
                ];
                let mut pixels = vec![0u8; (size.width * size.height * 4) as usize];
                for (iteration, (transfer, tf)) in [
                    (SurfaceRgbTransfer::Linear, Transfer::Linear),
                    (SurfaceRgbTransfer::Gamma22, Transfer::Gamma22),
                ]
                .into_iter()
                .enumerate()
                {
                    gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(producer.framebuffer()));
                    for cap in DISABLED {
                        gl.disable(cap);
                    }
                    gl.enable(glow::SCISSOR_TEST);
                    gl.color_mask(true, true, true, true);
                    for (index, (x, y, width, height)) in regions.into_iter().enumerate() {
                        let p = colors[(index + iteration) % 4];
                        gl.scissor(x, y, width, height);
                        gl.clear_color(
                            p[0] as f32 / 255.,
                            p[1] as f32 / 255.,
                            p[2] as f32 / 255.,
                            p[3] as f32 / 255.,
                        );
                        gl.clear(glow::COLOR_BUFFER_BIT);
                    }
                    gl.disable(glow::SCISSOR_TEST);
                    if gl.get_error() != glow::NO_ERROR {
                        return Err(io::Error::other("private RGB pattern write failed").into());
                    }
                    let producer_fence =
                        NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                    let mut arg = DmabufSyncFile {
                        flags: 2,
                        fd: producer_fence.as_raw_fd(),
                    };
                    if libc::ioctl(handle.planes()[0].fd().as_raw_fd(), IMPORT_READ, &mut arg) < 0 {
                        return Err(io::Error::last_os_error().into());
                    }
                    wait_native_acquire(
                        egl,
                        display,
                        export_reader_acquire(handle.planes()[0].fd())?,
                    )?;
                    if !surface.buffer.set_rgb_transfer_candidate(transfer) {
                        return Err(io::Error::other("private RGB tag rejected").into());
                    }
                    store.prepare(gl, &surface, reader.texture(), None)?;
                    let completion =
                        NativeRenderFence::export_submission_fd(egl, display, gl, functions)?;
                    import_reader_completion(handle.planes()[0].fd(), completion.as_fd())?;
                    let texture = store
                        .texture(surface.surface_id)
                        .ok_or_else(|| io::Error::other("private RGB conversion missing"))?;
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(store.fbo));
                    gl.framebuffer_texture_2d(
                        glow::READ_FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(texture),
                        0,
                    );
                    if gl.check_framebuffer_status(glow::READ_FRAMEBUFFER)
                        != glow::FRAMEBUFFER_COMPLETE
                    {
                        return Err(io::Error::other("private RGB readback incomplete").into());
                    }
                    gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                    gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                    gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
                    gl.pixel_store_i32(glow::PACK_SKIP_ROWS, 0);
                    gl.pixel_store_i32(glow::PACK_SKIP_PIXELS, 0);
                    gl.read_pixels(
                        0,
                        0,
                        w,
                        h,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut pixels)),
                    );
                    gl.framebuffer_texture_2d(
                        glow::READ_FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        None,
                        0,
                    );
                    if gl.get_error() != glow::NO_ERROR {
                        return Err(io::Error::other("private RGB readback failed").into());
                    }
                    let encoding = |transfer| RgbEncoding {
                        gamut: Gamut::Srgb,
                        transfer,
                        peak_nits: 100.,
                    };
                    let reference = RgbTransform::new(encoding(tf), encoding(Transfer::Srgb))
                        .map_err(|_| io::Error::other("private RGB reference unavailable"))?;
                    for (index, actual) in pixels.chunks_exact(4).enumerate() {
                        let x = index as i32 % w;
                        let y = index as i32 / w;
                        let p = colors[(usize::from(x >= w / 2)
                            + 2 * usize::from(y >= h / 2)
                            + iteration)
                            % 4];
                        let a = f64::from(p[3]);
                        let rgb = if a == 0. {
                            [0.; 3]
                        } else {
                            reference
                                .evaluate([
                                    f64::from(p[0]) / a,
                                    f64::from(p[1]) / a,
                                    f64::from(p[2]) / a,
                                ])
                                .map_err(|_| io::Error::other("private RGB reference failed"))?
                        };
                        if actual[3] != p[3]
                            || (0..3).any(|c| actual[c].abs_diff((rgb[c] * a).round() as u8) > 1)
                        {
                            return Err(io::Error::other(format!(
                                "private RGB mismatch {transfer:?} at {x},{y}: {actual:?}"
                            ))
                            .into());
                        }
                    }
                }
                Ok(())
            })();
            // Diagnostic only: settle any enqueued reads/writes before
            // deleting the private objects, also on failure.
            gl.finish();
            reader.destroy(gl, egl, display);
            producer.destroy(gl, egl, display);
            run
        })();
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_draw);
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, old_read);
        gl.bind_texture(glow::TEXTURE_2D, old_tex);
        gl.active_texture(old_active);
        gl.bind_buffer(glow::PIXEL_PACK_BUFFER, old_pack);
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, old_alignment);
        gl.pixel_store_i32(glow::PACK_ROW_LENGTH, old_row);
        gl.pixel_store_i32(glow::PACK_SKIP_ROWS, old_skip_rows);
        gl.pixel_store_i32(glow::PACK_SKIP_PIXELS, old_skip_pixels);
        gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
        gl.scissor(scissor[0], scissor[1], scissor[2], scissor[3]);
        gl.color_mask(mask[0], mask[1], mask[2], mask[3]);
        for (cap, on) in DISABLED.into_iter().zip(enabled) {
            if on {
                gl.enable(cap);
            } else {
                gl.disable(cap);
            }
        }
        store.destroy(gl);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rgb_test_surface() -> RenderableSurface {
        use oblivion_one::{
            compositor::RenderableSurfaceDamage,
            render_backend::buffer::{BufferSize, CommittedSurfaceBuffer},
        };
        let surface = RenderableSurface {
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
        surface
    }

    #[test]
    fn rgb_region_planner_conservatively_covers_all_damage() {
        let mut seed = 19u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as u32
        };
        for n in 0..=33 {
            for _ in 0..64 {
                let rects = (0..n)
                    .map(|_| SurfaceDamageRect {
                        x: next() % 40,
                        y: next() % 32,
                        width: next() % 12,
                        height: next() % 12,
                    })
                    .collect::<Vec<_>>();
                let plan = plan_conversion_regions(&rects, (32, 24));
                let covered = |x, y| match &plan {
                    ConversionDamage::Full => true,
                    ConversionDamage::Empty => false,
                    ConversionDamage::Rect(r) => {
                        (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
                    }
                    ConversionDamage::Regions(rs) => {
                        assert!(rs.len() <= 4);
                        rs.iter().any(|r| {
                            (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
                        })
                    }
                };
                for y in 0..24 {
                    for x in 0..32 {
                        if rects.iter().any(|r| {
                            (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
                        }) {
                            assert!(covered(x, y));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rgb_partial_damage_matches_full_conversion_and_restores_scissor() {
        use crate::egl_renderer::tests::GlesEffectTestHarness;
        use oblivion_one::{
            compositor::SurfaceCommitCounter,
            render_backend::buffer::{BufferSize, CommittedSurfaceBuffer},
        };
        let h = GlesEffectTestHarness::new(2, 2);
        let gl = &h.gl;
        let mut store = RgbColorStore::new(gl).unwrap();
        let mut reference = RgbColorStore::new(gl).unwrap();
        let mut surface = rgb_test_surface();
        let (w, hgt) = (8, 6);
        let size = BufferSize::new(w, hgt).unwrap();
        let id = surface.buffer_identity().clone();
        let sync = |floor: Option<u64>, current, authoritative| SurfaceResourceSyncState {
            surface_id: 7,
            complete_since: floor.map(SurfaceCommitCounter),
            current_commit: SurfaceCommitCounter(current),
            authoritative,
        };
        unsafe {
            let source = gl.create_texture().unwrap();
            let fbo = gl.create_framebuffer().unwrap();
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w as i32, hgt as i32);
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
            let upload = |pixels: &[u8]| {
                gl.bind_texture(glow::TEXTURE_2D, Some(source));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    w as i32,
                    hgt as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(pixels)),
                );
            };
            let read = |texture: glow::Texture| {
                gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(fbo));
                gl.framebuffer_texture_2d(
                    glow::READ_FRAMEBUFFER,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(texture),
                    0,
                );
                assert_eq!(
                    gl.check_framebuffer_status(glow::READ_FRAMEBUFFER),
                    glow::FRAMEBUFFER_COMPLETE
                );
                let mut out = vec![0u8; (w * hgt * 4) as usize];
                gl.read_pixels(
                    0,
                    0,
                    w as i32,
                    hgt as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut out)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
                out
            };
            for (format, transfer) in [
                (DrmFormat::Argb8888, SurfaceRgbTransfer::Linear),
                (DrmFormat::Xrgb8888, SurfaceRgbTransfer::Gamma22),
            ] {
                let mut pixels = vec![0u8; (w * hgt * 4) as usize];
                for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
                    p.copy_from_slice(&[(i * 3 % 97) as u8, 32, 64, 128]);
                }
                surface.buffer = CommittedSurfaceBuffer::shm_snapshot_with_format(
                    id.clone(),
                    size,
                    vec![0; (w * hgt) as usize],
                    format,
                );
                assert!(surface.buffer.set_rgb_transfer(transfer));
                surface.generation += 1;
                surface.damage = RenderableSurfaceDamage::Full;
                upload(&pixels);
                store
                    .prepare_shm(gl, &surface, source, sync(None, 1, true), false)
                    .unwrap();
                let before = read(store.texture(7).unwrap());
                let rect = SurfaceDamageRect {
                    x: 2,
                    y: 3,
                    width: 3,
                    height: 2,
                };
                for y in rect.y..rect.y + rect.height {
                    for x in rect.x..rect.x + rect.width {
                        let i = ((y * w + x) * 4) as usize;
                        pixels[i..i + 4].copy_from_slice(&[8, 17, 23, 32]);
                    }
                }
                upload(&pixels);
                surface.generation += 1;
                surface.commit_sequence.0 += 1;
                surface.damage = RenderableSurfaceDamage::Partial(vec![rect]);
                store.retain(gl, std::iter::once(&surface));
                assert_eq!(store.lookup(7), Some(None));
                let key = Key::new(&surface, source);
                assert_eq!(
                    conversion_damage(
                        store.entries.get(&7),
                        key,
                        &surface,
                        Some(sync(Some(1), 2, true))
                    ),
                    ConversionDamage::Rect(rect)
                );
                gl.scissor(1, 2, 3, 4);
                gl.enable(glow::SCISSOR_TEST);
                store
                    .prepare_shm(gl, &surface, source, sync(Some(1), 2, true), true)
                    .unwrap();
                assert!(gl.is_enabled(glow::SCISSOR_TEST));
                let mut box_ = [0; 4];
                gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut box_);
                assert_eq!(box_, [1, 2, 3, 4]);
                let after = read(store.texture(7).unwrap());
                reference.prepare(gl, &surface, source, None).unwrap();
                assert_eq!(after, read(reference.texture(7).unwrap()));
                assert_ne!(before, after);
                for y in 0..hgt {
                    for x in 0..w {
                        if !(rect.x..rect.x + rect.width).contains(&x)
                            || !(rect.y..rect.y + rect.height).contains(&y)
                        {
                            let i = ((y * w + x) * 4) as usize;
                            assert_eq!(&before[i..i + 4], &after[i..i + 4]);
                        }
                    }
                }
                surface.generation += 1;
                surface.commit_sequence.0 += 1;
                surface.damage = RenderableSurfaceDamage::Empty;
                store.retain(gl, std::iter::once(&surface));
                assert_eq!(
                    conversion_damage(
                        store.entries.get(&7),
                        Key::new(&surface, source),
                        &surface,
                        Some(sync(Some(2), 3, true))
                    ),
                    ConversionDamage::Empty
                );
                store
                    .prepare_shm(gl, &surface, source, sync(Some(2), 3, true), true)
                    .unwrap();
                assert_eq!(read(store.texture(7).unwrap()), after);
                surface.damage = RenderableSurfaceDamage::Partial(vec![rect]);
                for st in [
                    sync(None, 4, true),
                    sync(Some(4), 5, true),
                    sync(Some(3), 2, true),
                    sync(Some(3), 4, false),
                ] {
                    assert_eq!(
                        conversion_damage(
                            store.entries.get(&7),
                            Key::new(&surface, source),
                            &surface,
                            Some(st)
                        ),
                        ConversionDamage::Full
                    );
                }
                let corners = [
                    SurfaceDamageRect {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                    },
                    SurfaceDamageRect {
                        x: w - 1,
                        y: hgt - 1,
                        width: 1,
                        height: 1,
                    },
                ];
                for r in corners {
                    let i = ((r.y * w + r.x) * 4) as usize;
                    pixels[i..i + 4].copy_from_slice(&[20, 25, 30, 64]);
                }
                upload(&pixels);
                surface.generation += 1;
                surface.commit_sequence.0 += 1;
                surface.damage = RenderableSurfaceDamage::Partial(corners.to_vec());
                store.retain(gl, std::iter::once(&surface));
                assert!(
                    matches!(conversion_damage(store.entries.get(&7),Key::new(&surface,source),&surface,Some(sync(Some(3),4,true))),ConversionDamage::Regions(ref r) if r.len()==2)
                );
                store
                    .prepare_shm(gl, &surface, source, sync(Some(3), 4, true), true)
                    .unwrap();
                reference.prepare(gl, &surface, source, None).unwrap();
                assert_eq!(
                    read(store.texture(7).unwrap()),
                    read(reference.texture(7).unwrap())
                );
                store.invalidate(7);
                assert_eq!(
                    conversion_damage(
                        store.entries.get(&7),
                        Key::new(&surface, source),
                        &surface,
                        Some(sync(Some(3), 4, true))
                    ),
                    ConversionDamage::Full
                );
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(source);
        }
        store.destroy(gl);
        reference.destroy(gl);
    }

    #[test]
    fn rgb_prepass_restores_actual_gl_state_on_miss_and_hit() {
        use crate::egl_renderer::tests::GlesEffectTestHarness;
        let h = GlesEffectTestHarness::new(2, 2);
        let gl = &h.gl;
        let mut store = RgbColorStore::new(gl).unwrap();
        let mut surface = rgb_test_surface();
        assert!(surface.buffer.set_rgb_transfer(SurfaceRgbTransfer::Linear));
        unsafe {
            let source = gl.create_texture().unwrap();
            let other = gl.create_texture().unwrap();
            let sampler = gl.create_sampler().unwrap();
            let vao = gl.create_vertex_array().unwrap();
            let draw = gl.create_framebuffer().unwrap();
            let read = gl.create_framebuffer().unwrap();
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, 2, 2);
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                2,
                2,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&[64; 16])),
            );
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
            gl.bind_sampler(0, Some(sampler));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(other));
            gl.bind_vertex_array(Some(vao));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
            gl.viewport(3, 5, 7, 9);
            gl.color_mask(false, true, false, true);
            for (index, cap) in DISABLED.into_iter().enumerate() {
                if index % 2 == 0 {
                    gl.enable(cap);
                } else {
                    gl.disable(cap);
                }
            }
            let old_program = gl.get_parameter_program(glow::CURRENT_PROGRAM);
            for journal in [None, Some(17), Some(17)] {
                store.prepare(gl, &surface, source, journal).unwrap();
                assert!(store.texture(surface.surface_id).is_some());
                assert_eq!(
                    gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING),
                    Some(draw)
                );
                assert_eq!(
                    gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING),
                    Some(read)
                );
                assert_eq!(
                    gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING),
                    Some(vao)
                );
                assert_eq!(gl.get_parameter_program(glow::CURRENT_PROGRAM), old_program);
                assert_eq!(
                    gl.get_parameter_i32(glow::ACTIVE_TEXTURE),
                    glow::TEXTURE1 as i32
                );
                assert_eq!(
                    gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
                    Some(other)
                );
                gl.active_texture(glow::TEXTURE0);
                assert_eq!(
                    gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
                    Some(source)
                );
                assert_eq!(
                    gl.get_parameter_sampler(glow::SAMPLER_BINDING),
                    Some(sampler)
                );
                gl.active_texture(glow::TEXTURE1);
                let mut viewport = [0; 4];
                gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
                assert_eq!(viewport, [3, 5, 7, 9]);
                assert_eq!(
                    gl.get_parameter_bool_array::<4>(glow::COLOR_WRITEMASK),
                    [false, true, false, true]
                );
                for (index, cap) in DISABLED.into_iter().enumerate() {
                    assert_eq!(gl.is_enabled(cap), index % 2 == 0);
                }
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.bind_vertex_array(None);
            gl.bind_sampler(0, None);
            gl.delete_sampler(sampler);
            gl.delete_vertex_array(vao);
            gl.delete_framebuffer(draw);
            gl.delete_framebuffer(read);
            gl.delete_texture(source);
            gl.delete_texture(other);
        }
        store.destroy(gl);
    }

    #[test]
    #[ignore = "GPU timing diagnostic, not a CI performance assertion"]
    fn rgb_prepass_cost_benchmark() {
        use crate::egl_renderer::tests::GlesEffectTestHarness;
        use oblivion_one::render_backend::buffer::{BufferSize, CommittedSurfaceBuffer};
        use std::time::Instant;
        let h = GlesEffectTestHarness::new(2, 2);
        let gl = &h.gl;
        let mut store = RgbColorStore::new(gl).unwrap();
        let mut surface = rgb_test_surface();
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
            store.prepare(gl, &surface, source, Some(0)).unwrap();
            for _ in 0..8 {
                store.prepare(gl, &surface, source, None).unwrap();
            }
            unsafe {
                gl.finish();
            }
            store.prepare(gl, &surface, source, Some(0)).unwrap();
            let mut hit = Vec::new();
            for _ in 0..12 {
                let start = Instant::now();
                for _ in 0..10000 {
                    store.prepare(gl, &surface, source, Some(0)).unwrap();
                }
                hit.push(start.elapsed().as_nanos() as f64 / 10000.);
            }
            let mut miss = Vec::new();
            let mut submit = Vec::new();
            for _ in 0..20 {
                let start = Instant::now();
                store.prepare(gl, &surface, source, None).unwrap();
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
            use oblivion_one::compositor::SurfaceCommitCounter;
            let mut commit = 1u64;
            // capture only ID, not a reference to surface during mutation
            let sid = surface.surface_id;
            let sync = |old, current| SurfaceResourceSyncState {
                surface_id: sid,
                complete_since: Some(SurfaceCommitCounter(old)),
                current_commit: SurfaceCommitCounter(current),
                authoritative: true,
            };
            store
                .prepare_shm(gl, &surface, source, sync(0, commit), false)
                .unwrap();
            let shapes = [
                (
                    "1%",
                    vec![SurfaceDamageRect {
                        x: 0,
                        y: 0,
                        width: w / 10,
                        height: height / 10,
                    }],
                ),
                (
                    "5%",
                    vec![SurfaceDamageRect {
                        x: 0,
                        y: 0,
                        width: w / 5,
                        height: height / 4,
                    }],
                ),
                (
                    "25%",
                    vec![SurfaceDamageRect {
                        x: 0,
                        y: 0,
                        width: w / 2,
                        height: height / 2,
                    }],
                ),
                (
                    "50%",
                    vec![SurfaceDamageRect {
                        x: 0,
                        y: 0,
                        width: w,
                        height: height / 2,
                    }],
                ),
                (
                    "sparse4",
                    vec![
                        SurfaceDamageRect {
                            x: 0,
                            y: 0,
                            width: w / 10,
                            height: height / 10,
                        },
                        SurfaceDamageRect {
                            x: w - w / 10,
                            y: 0,
                            width: w / 10,
                            height: height / 10,
                        },
                        SurfaceDamageRect {
                            x: 0,
                            y: height - height / 10,
                            width: w / 10,
                            height: height / 10,
                        },
                        SurfaceDamageRect {
                            x: w - w / 10,
                            y: height - height / 10,
                            width: w / 10,
                            height: height / 10,
                        },
                    ],
                ),
                ("full", vec![SurfaceDamageRect::full(w, height)]),
            ];
            for (name, rects) in shapes {
                let plan = plan_conversion_regions(&rects, (w, height));
                surface.damage = RenderableSurfaceDamage::Partial(rects);
                let (draws, pixels) = match &plan {
                    ConversionDamage::Full => (1, u64::from(w) * u64::from(height)),
                    ConversionDamage::Empty => (0, 0),
                    ConversionDamage::Rect(r) => (1, rect_area(*r)),
                    ConversionDamage::Regions(rs) => {
                        (rs.len(), rs.iter().copied().map(rect_area).sum())
                    }
                };
                let mut submits = Vec::new();
                let mut totals = Vec::new();
                for i in 0..40 {
                    surface.generation += 1;
                    surface.commit_sequence.0 += 1;
                    let now = Instant::now();
                    store
                        .prepare_shm(gl, &surface, source, sync(commit, commit + 1), true)
                        .unwrap();
                    let submit = now.elapsed().as_secs_f64() * 1e6;
                    unsafe {
                        gl.finish();
                    }
                    let total = now.elapsed().as_secs_f64() * 1e6;
                    commit += 1;
                    if i >= 8 {
                        submits.push(submit);
                        totals.push(total);
                    }
                }
                eprintln!(
                    "RGB damage {w}x{height} {name}: draws {draws}, pixels {pixels}, submit {:.2} us, total {:.2} us",
                    median(&mut submits),
                    median(&mut totals)
                );
            }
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
