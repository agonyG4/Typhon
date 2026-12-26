mod dmabuf_import;
mod dmabuf_registry;
mod image;
mod rgb_color;
pub(in crate::egl_renderer) mod surface;
#[cfg(test)]
mod tests;
mod ui;
mod upload;
#[cfg(feature = "vulkan-yuv")]
pub(in crate::egl_renderer) mod yuv_external;
#[cfg(feature = "vulkan-yuv")]
#[allow(dead_code)] // Activated only after protocol and buffer admission qualification.
mod yuv_vulkan;
#[cfg(feature = "vulkan-yuv")]
#[allow(unused_imports)]
pub(in crate::egl_renderer) use yuv_vulkan::YuvTextureLease;

pub(crate) use image::EglImageGuard;

use std::collections::HashMap;

use khronos_egl as egl;
use oblivion_one::{compositor, cursor_theme::CompositorCursorImage};

#[cfg(test)]
use super::EglDrawLayer;
use super::{EglInstance, GlEglImageTargetTexture2DOes, GlesSceneFrameStats, RendererResult};
use dmabuf_registry::DmabufResourceState;
use image::EglImageResource;
use surface::EglSurfaceResource;
use surface::SurfaceResourceStore;
use ui::DecorationResourceKey;
use ui::UiResourceStore;
use upload::UploadScratch;

/// The native wallpaper consumer uses the same validated DMA-BUF import and
/// residency accounting as ordinary surfaces, but owns the producer pool.
#[cfg(feature = "wallpaper-runtime")]
pub(super) struct WallpaperImportedImage(EglImageResource);

#[cfg(feature = "wallpaper-runtime")]
impl WallpaperImportedImage {
    pub(super) fn import(
        egl: &EglInstance,
        display: egl::Display,
        gl: &glow::Context,
        handle: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
    ) -> RendererResult<Self> {
        use glow::HasContext;
        let previous = unsafe { gl.get_parameter_texture(glow::TEXTURE_BINDING_2D) };
        let importer =
            dmabuf_import::DmabufImporter::new(super::load_egl_image_target_texture_2d(egl));
        let result = importer.create_resource(gl, egl, display, handle);
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, previous);
        }
        result.map(Self)
    }
    pub(super) fn texture(&self) -> glow::Texture {
        self.0.texture
    }
    pub(super) fn destroy(self, egl: &EglInstance, display: egl::Display, gl: &glow::Context) {
        image::destroy_image_resource(gl, egl, display, self.0);
    }
}

/// One read-only borrowed route to ordinary compositor-owned textures.
/// Lifecycle retained textures are resolved separately through EffectRuntime.
#[derive(Clone, Copy)]
pub(in crate::egl_renderer) struct ResourceTextureView<'a> {
    surfaces: &'a HashMap<u32, EglSurfaceResource>,
    rgb_color: Option<&'a rgb_color::RgbColorStore>,
    #[cfg(feature = "vulkan-yuv")]
    yuv_vulkan: Option<&'a yuv_vulkan::YuvRenderBridge>,
    #[cfg(feature = "vulkan-yuv")]
    yuv_external: Option<&'a yuv_external::ExternalYuvStore>,
    dmabuf_registry: &'a DmabufResourceState,
    frames: &'a HashMap<compositor::ServerFrameColor, EglImageResource>,
    decorations: &'a HashMap<DecorationResourceKey, EglImageResource>,
    cursor: Option<&'a EglImageResource>,
    resize_morphs: &'a super::resize_morph::ResizeMorphStore,
    wallpaper_texture: Option<glow::Texture>,
    wallpaper_surface: Option<u32>,
    #[cfg(feature = "wallpaper-runtime")]
    static_texture: Option<glow::Texture>,
    #[cfg(feature = "wallpaper-runtime")]
    static_surface: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SurfaceBufferSourceDiagnostic {
    Shm,
    Dmabuf,
}

impl SurfaceBufferSourceDiagnostic {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Shm => "shm",
            Self::Dmabuf => "dmabuf",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SurfaceRenderBackendDiagnostic {
    NativeWayland,
    Xwayland,
}

impl SurfaceRenderBackendDiagnostic {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NativeWayland => "native_wayland",
            Self::Xwayland => "xwayland",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SurfaceDrawDiagnosticIdentity {
    pub(crate) surface_id: u32,
    pub(crate) generation: u64,
    pub(crate) commit_sequence: u64,
    pub(crate) buffer_id: u64,
    pub(crate) buffer_source: SurfaceBufferSourceDiagnostic,
    pub(crate) buffer_width: u32,
    pub(crate) buffer_height: u32,
    pub(crate) render_backend: SurfaceRenderBackendDiagnostic,
    pub(crate) dmabuf_fourcc: Option<u32>,
    pub(crate) dmabuf_plane_count: usize,
    pub(crate) dmabuf_plane0_modifier: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResourceSurfaceDiagnosticIdentity {
    pub(crate) resource_present: bool,
    pub(crate) resource_egl_image_backed: bool,
    pub(crate) resource_generation: u64,
    pub(crate) resource_dmabuf_backed: bool,
    pub(crate) resource_dmabuf_buffer_id: u64,
    pub(crate) resource_shm_synced_commit: Option<u64>,
}

impl ResourceTextureView<'_> {
    #[cfg(feature = "vulkan-yuv")]
    pub(in crate::egl_renderer) fn external_yuv_for_surface(
        &self,
        id: u32,
    ) -> Option<yuv_external::ExternalDraw> {
        if self.rgb_color.is_some_and(|store| store.lookup(id).is_some()) {
            return None;
        }
        self.yuv_external?.draw(id)
    }

    pub(in crate::egl_renderer) fn texture_for_surface(
        &self,
        surface_id: u32,
    ) -> Option<glow::Texture> {
        if let Some(texture) = self.rgb_color.and_then(|store| store.lookup(surface_id)) {
            return texture;
        }
        if self.wallpaper_surface == Some(surface_id) && self.wallpaper_texture.is_some() {
            return self.wallpaper_texture;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if self.static_surface == Some(surface_id) && self.static_texture.is_some() {
            return self.static_texture;
        }
        #[cfg(feature = "vulkan-yuv")]
        if let Some(texture) = self
            .yuv_vulkan
            .and_then(|bridge| bridge.surface_texture(surface_id))
        {
            return Some(texture);
        }
        match self.surfaces.get(&surface_id)? {
            EglSurfaceResource::Uploaded { image, .. } => Some(image.texture),
            EglSurfaceResource::Dmabuf { key } => self.dmabuf_registry.texture_for_key(key),
        }
    }

    pub(crate) fn surface_diagnostic_identity(
        &self,
        surface_id: u32,
    ) -> Option<ResourceSurfaceDiagnosticIdentity> {
        #[cfg(feature = "vulkan-yuv")]
        if let Some((buffer_id, generation)) = self
            .yuv_vulkan
            .and_then(|bridge| bridge.surface_identity(surface_id))
        {
            return Some(ResourceSurfaceDiagnosticIdentity {
                resource_present: true,
                resource_egl_image_backed: true,
                resource_generation: generation,
                resource_dmabuf_backed: true,
                resource_dmabuf_buffer_id: buffer_id,
                resource_shm_synced_commit: None,
            });
        }
        match self.surfaces.get(&surface_id)? {
            EglSurfaceResource::Uploaded {
                image,
                shm_synced_commit,
            } => Some(ResourceSurfaceDiagnosticIdentity {
                resource_present: true,
                resource_egl_image_backed: image.egl_image.is_some(),
                resource_generation: image.generation,
                resource_dmabuf_backed: false,
                resource_dmabuf_buffer_id: 0,
                resource_shm_synced_commit: shm_synced_commit.map(|commit| commit.0),
            }),
            EglSurfaceResource::Dmabuf { key } => {
                let (generation, egl_image_backed) =
                    self.dmabuf_registry.diagnostic_identity(key)?;
                Some(ResourceSurfaceDiagnosticIdentity {
                    resource_present: true,
                    resource_egl_image_backed: egl_image_backed,
                    resource_generation: generation,
                    resource_dmabuf_backed: true,
                    resource_dmabuf_buffer_id: key.buffer_id().get(),
                    resource_shm_synced_commit: None,
                })
            }
        }
    }

    pub(in crate::egl_renderer) fn texture_for_frame(
        &self,
        color: compositor::ServerFrameColor,
    ) -> Option<glow::Texture> {
        if color == compositor::ServerFrameColor::OutputBackground
            && self.wallpaper_surface.is_none()
            && self.wallpaper_texture.is_some()
        {
            return self.wallpaper_texture;
        }
        #[cfg(feature = "wallpaper-runtime")]
        if color == compositor::ServerFrameColor::OutputBackground
            && self.static_surface.is_none() && self.static_texture.is_some() {
            return self.static_texture;
        }
        self.frames.get(&color).map(|resource| resource.texture)
    }

    pub(in crate::egl_renderer) fn texture_for_solid_decoration(
        &self,
        color: u32,
    ) -> Option<glow::Texture> {
        self.decorations
            .get(&DecorationResourceKey::Solid(color))
            .map(|resource| resource.texture)
    }

    pub(in crate::egl_renderer) fn texture_for_decoration_asset(
        &self,
        asset_id: u64,
    ) -> Option<glow::Texture> {
        self.decorations
            .get(&DecorationResourceKey::Asset(asset_id))
            .map(|resource| resource.texture)
    }

    pub(in crate::egl_renderer) fn texture_for_resize_morph(
        &self,
        root_surface_id: u32,
    ) -> Option<glow::Texture> {
        self.resize_morphs.texture(root_surface_id)
    }

    /// Texture of a window's own draw command.
    pub(in crate::egl_renderer) fn texture_for_draw_layer(
        &self,
        layer: super::EglDrawLayer,
    ) -> Option<glow::Texture> {
        use super::EglDrawLayer;
        match layer {
            EglDrawLayer::Solid(color) => self.texture_for_frame(color),
            EglDrawLayer::SolidRgba(color) => self.texture_for_solid_decoration(color),
            EglDrawLayer::DecorationAsset(asset) => self.texture_for_decoration_asset(asset),
            EglDrawLayer::Surface(surface_id) => self.texture_for_surface(surface_id),
            EglDrawLayer::ResizeMorph(root) => self.texture_for_resize_morph(root),
            EglDrawLayer::LifecycleOverlay(_)
            | EglDrawLayer::LifecycleResolvedVisual(_)
            | EglDrawLayer::Cursor => None,
        }
    }

    /// Texture a command was drawn with in the previous frame. A client may
    /// have destroyed that buffer since; its import lives until this frame's
    /// resources are reconciled.
    pub(in crate::egl_renderer) fn drawn_texture_for_draw_layer(
        &self,
        layer: super::EglDrawLayer,
    ) -> Option<glow::Texture> {
        self.texture_for_draw_layer(layer).or_else(|| {
            let super::EglDrawLayer::Surface(surface_id) = layer else {
                return None;
            };
            match self.surfaces.get(&surface_id)? {
                EglSurfaceResource::Uploaded { .. } => None,
                EglSurfaceResource::Dmabuf { key } => {
                    self.dmabuf_registry.drawn_texture_for_key(key)
                }
            }
        })
    }

    pub(in crate::egl_renderer) fn cursor_texture(&self) -> Option<glow::Texture> {
        self.cursor.map(|resource| resource.texture)
    }

    pub(in crate::egl_renderer) fn cursor_size(&self) -> Option<(u32, u32)> {
        self.cursor.map(|resource| resource.size)
    }
}

/// The single renderer-side owner for ordinary surface, DMA-BUF, and UI
/// image resources. GL/EGL handles remain operation arguments.
pub(super) struct RendererResourceState {
    surfaces: SurfaceResourceStore,
    dmabuf: DmabufResourceState,
    ui: UiResourceStore,
    upload: UploadScratch,
    pub(super) resize_morphs: super::resize_morph::ResizeMorphStore,
    rgb_color: Option<Box<rgb_color::RgbColorStore>>,
    #[cfg(feature = "vulkan-yuv")]
    yuv_vulkan: Option<Box<yuv_vulkan::YuvRenderBridge>>,
    #[cfg(feature = "vulkan-yuv")]
    yuv_external: Option<Box<yuv_external::ExternalYuvStore>>,
    #[cfg(feature = "vulkan-yuv")]
    yuv_external_unavailable: bool,
    wallpaper_texture: Option<glow::Texture>,
    wallpaper_surface: Option<u32>,
    #[cfg(feature = "wallpaper-runtime")]
    wallpaper_pixel_revision: u64,
    #[cfg(feature = "wallpaper-runtime")]
    lock_wallpaper: bool,
    #[cfg(feature = "wallpaper-runtime")]
    animate_lock_wallpaper: bool,
    #[cfg(feature = "wallpaper-runtime")]
    static_image: Option<EglImageResource>,
    #[cfg(feature = "wallpaper-runtime")]
    static_surface: Option<u32>,
    #[cfg(feature = "wallpaper-runtime")]
    static_visible: bool,
    #[cfg(feature = "wallpaper-runtime")]
    static_attempted: bool,
    #[cfg(feature = "wallpaper-runtime")]
    static_failed: Option<(u64,(u32,u32))>,
}

impl RendererResourceState {
    pub(super) fn new(image_target_texture_2d: Option<GlEglImageTargetTexture2DOes>) -> Self {
        Self {
            surfaces: SurfaceResourceStore::default(),
            dmabuf: DmabufResourceState::new(image_target_texture_2d),
            ui: UiResourceStore::default(),
            upload: UploadScratch::default(),
            resize_morphs: Default::default(),
            rgb_color: None,
            #[cfg(feature = "vulkan-yuv")]
            yuv_vulkan: None,
            #[cfg(feature = "vulkan-yuv")]
            yuv_external: None,
            #[cfg(feature = "vulkan-yuv")]
            yuv_external_unavailable: false,
            wallpaper_texture: None,
            wallpaper_surface: None,
            #[cfg(feature = "wallpaper-runtime")]
            wallpaper_pixel_revision: 0,
            #[cfg(feature = "wallpaper-runtime")]
            lock_wallpaper: false,
            #[cfg(feature = "wallpaper-runtime")]
            animate_lock_wallpaper: false,
            #[cfg(feature = "wallpaper-runtime")]
            static_image: None,
            #[cfg(feature = "wallpaper-runtime")]
            static_surface: None,
            #[cfg(feature = "wallpaper-runtime")]
            static_visible: false,
            #[cfg(feature = "wallpaper-runtime")]
            static_attempted: false,
            #[cfg(feature = "wallpaper-runtime")]
            static_failed: None,
        }
    }

    #[cfg(feature = "vulkan-yuv")]
    pub(in crate::egl_renderer) fn begin_external_yuv_frame(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) {
        if let Some(store) = self.yuv_external.as_mut() {
            store.finish_frame(gl, egl, display);
            store.begin_frame(gl, egl, display);
        }
    }
    #[cfg(feature = "vulkan-yuv")]
    pub(in crate::egl_renderer) fn finish_external_yuv_frame(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
    ) {
        if let Some(store) = self.yuv_external.as_mut() {
            store.finish_frame(gl, egl, display);
        }
    }
    /// Explicit auxiliary YUV entrypoint, deliberately outside ordinary
    /// surface admission. Client acquire/release must be wired before use.
    #[cfg(feature = "vulkan-yuv")]
    #[allow(dead_code)]
    pub(in crate::egl_renderer) fn prepare_yuv_texture(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        ids: &mut oblivion_one::render_backend::buffer::BufferIdAllocator,
        source_id: &oblivion_one::render_backend::buffer::BufferIdentity,
        source: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
        conversion: oblivion_one::render_backend::yuv::Yuv420Conversion,
        acquire: Option<std::os::fd::OwnedFd>,
    ) -> RendererResult<YuvTextureLease> {
        if self.yuv_vulkan.is_none() {
            self.yuv_vulkan = Some(Box::new(yuv_vulkan::YuvRenderBridge::new(egl, display)?));
        }
        self.yuv_vulkan.as_mut().unwrap().prepare(
            gl, egl, display, ids, source_id, source, conversion, acquire,
        )
    }

    #[cfg(feature = "vulkan-yuv")]
    #[allow(dead_code)]
    pub(in crate::egl_renderer) fn release_yuv_texture(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        lease: YuvTextureLease,
    ) -> RendererResult<()> {
        let bridge = self
            .yuv_vulkan
            .as_mut()
            .ok_or_else(|| std::io::Error::other("YUV bridge not initialized"))?;
        bridge.release(gl, egl, display, lease)
    }

    /// Explicit qualification harness only. Production does not yet have
    /// an authorized nonidentity DMA-BUF qualification producer.
    #[cfg(test)]
    pub(in crate::egl_renderer) fn record_qualified_rgb_source(
        &mut self, gl:&glow::Context, egl:&EglInstance, display:egl::Display,
        handle:&oblivion_one::render_backend::buffer::DmabufBufferHandle,
    )->RendererResult<()> {
        if self.rgb_color.is_none(){
            self.rgb_color=Some(Box::new(rgb_color::RgbColorStore::new(gl)?));
        }
        self.rgb_color.as_mut().unwrap().record_qualified_source(egl,display,handle)
    }

    pub(in crate::egl_renderer) fn texture_view(&self) -> ResourceTextureView<'_> {
        #[cfg(feature = "wallpaper-runtime")]
        let locked = self.lock_wallpaper;
        #[cfg(not(feature = "wallpaper-runtime"))]
        let locked = false;
        #[cfg(feature = "wallpaper-runtime")]
        let wallpaper_texture = self.effective_wallpaper_texture();
        #[cfg(not(feature = "wallpaper-runtime"))]
        let wallpaper_texture = self.wallpaper_texture;
        ResourceTextureView {
            surfaces: &self.surfaces.resources,
            rgb_color: self.rgb_color.as_deref(),
            #[cfg(feature = "vulkan-yuv")]
            yuv_vulkan: self.yuv_vulkan.as_deref(),
            #[cfg(feature = "vulkan-yuv")]
            yuv_external: self.yuv_external.as_deref(),
            dmabuf_registry: &self.dmabuf,
            frames: &self.ui.frames,
            decorations: &self.ui.decorations,
            cursor: self.ui.cursor.as_ref(),
            resize_morphs: &self.resize_morphs,
            // On lock, the native wallpaper texture can only back the output background.
            wallpaper_texture,
            wallpaper_surface: if locked { None } else { self.wallpaper_surface },
            #[cfg(feature = "wallpaper-runtime")]
            static_texture: self.static_texture(),
            #[cfg(feature = "wallpaper-runtime")]
            static_surface: if locked { None } else { self.static_surface },
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn set_lock_wallpaper(&mut self, locked: bool, animated: bool) -> bool {
        let changed = (self.lock_wallpaper, self.animate_lock_wallpaper) != (locked, animated);
        self.lock_wallpaper = locked;
        self.animate_lock_wallpaper = animated;
        changed
    }

    #[cfg(feature = "wallpaper-runtime")]
    fn effective_wallpaper_texture(&self) -> Option<glow::Texture> {
        if !self.lock_wallpaper || self.animate_lock_wallpaper {
            self.wallpaper_texture
        } else {
            None
        }
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn set_wallpaper_texture(&mut self, texture: Option<glow::Texture>) -> bool {
        let changed = self.wallpaper_texture != texture;
        self.wallpaper_texture = texture;
        changed
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn set_wallpaper_surface(&mut self, surface: Option<u32>) -> bool {
        let changed = self.wallpaper_texture.is_some() && self.wallpaper_surface != surface;
        self.wallpaper_surface = surface;
        changed
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn set_wallpaper_pixel_revision(&mut self, revision: u64) {
        self.wallpaper_pixel_revision = revision;
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn wallpaper_pixel_source(&self) -> Option<(super::geometry::EglDrawLayer, u64)> {
        let surface = if self.lock_wallpaper {
            self.effective_wallpaper_texture().or_else(|| self.static_texture())?;
            None
        } else if self.wallpaper_texture.is_some() { self.wallpaper_surface }
            else { self.static_texture()?; self.static_surface };
        let layer = surface.map_or(
            super::geometry::EglDrawLayer::Solid(compositor::ServerFrameColor::OutputBackground),
            super::geometry::EglDrawLayer::Surface,
        );
        Some((layer, self.wallpaper_pixel_revision))
    }

    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn wallpaper_color_layer(
        &self,
        paper: Option<u32>,
    ) -> Option<super::geometry::EglDrawLayer> {
        if let Some(paper) = paper.filter(|_| !self.lock_wallpaper) {
            return Some(super::geometry::EglDrawLayer::Surface(paper));
        }
        self.wallpaper_pixel_source().map(|(layer, _)| layer)
    }

    #[cfg(all(test, feature = "wallpaper-runtime"))]
    pub(super) fn test_set_static_texture(&mut self, texture: glow::Texture, paper: Option<u32>, visible: bool) {
        self.static_image = Some(EglImageResource {
            texture, size:(1,1), generation:1, egl_image:None,
            telemetry:image::EglImageResourceTelemetry::Untracked, bgra_storage:false,
        });
        self.static_surface=paper;
        self.static_visible=visible;
    }
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn has_native_static_background(&self) -> bool {
        self.static_texture().is_some()
            && (self.lock_wallpaper || self.static_surface.is_none())
            && self.effective_wallpaper_texture().is_none()
    }
    #[cfg(feature = "wallpaper-runtime")]
    fn static_texture(&self) -> Option<glow::Texture> {
        self.static_visible.then(|| self.static_image.as_ref().map(|r| r.texture)).flatten()
    }

    /// The renderer owns the upload; the manager never sees EGL handles.
    /// Invalid/unsupported input falls back to Paper's normal client buffer.
    #[cfg(feature = "wallpaper-runtime")]
    pub(super) fn sync_static_wallpaper(
        &mut self, gl: &glow::Context, egl: &EglInstance, display: egl::Display,
        size: (u32,u32), paper: Option<u32>, visible: bool,
    ) -> bool {
        if !super::static_wallpaper::enabled() { return false; }
        let previous = (self.static_texture(), self.static_surface);
        self.static_visible = visible;
        self.static_surface = paper;
        // A settled opaque fullscreen owner needs no wallpaper pixels.
        // Keep the current upload resident but defer replacement/rescaling
        // until a frame can actually sample it (including lock transition).
        if !visible {
            return previous != (self.static_texture(), self.static_surface);
        }
        let latest = super::static_wallpaper::latest(!self.static_attempted, self.lock_wallpaper);
        self.static_attempted = true;
        let mut changed = false;
        if let Some(asset) = latest {
            if self.static_failed == Some((asset.revision,size)) {
                self.static_visible=false;
                return previous != (self.static_texture(), self.static_surface);
            }
            if !self.static_image.as_ref().is_some_and(|r| r.generation==asset.revision && r.size==size) {
                let result = (|| {
                    let rgba = asset.raster(size.0,size.1)?;
                    let mut resource = image::create_uploaded_resource(gl,size.0,size.1,
                        crate::gpu_residency::GpuResourceClass::UiTextureBacking)?;
                    image::write_rgba_bytes_to_resource(gl,&resource,
                        compositor::SurfaceDamageRect::full(size.0,size.1),&rgba);
                    resource.generation=asset.revision;
                    Ok::<_,Box<dyn std::error::Error>>(resource)
                })();
                match result {
                    Ok(resource) => {
                        if let Some(old)=self.static_image.replace(resource) {
                            image::destroy_image_resource(gl,egl,display,old);
                        }
                        self.static_failed=None;
                        super::static_wallpaper::note_upload(asset.revision,true);
                        changed=true;
                        eprintln!("native static wallpaper: uploaded revision={} size={}x{}",asset.revision,size.0,size.1);
                    }
                    Err(error) => {
                        eprintln!("native static wallpaper: upload fallback: {error}");
                        self.static_failed=Some((asset.revision,size));
                        super::static_wallpaper::note_upload(asset.revision,false);
                        self.static_visible=false;
                    }
                }
            }
        } else if let Some(old)=self.static_image.take() {
            image::destroy_image_resource(gl,egl,display,old);
            changed=true;
        }
        changed || previous != (self.static_texture(), self.static_surface)
    }

    pub(super) fn next_upload_maintenance_deadline(&self) -> Option<std::time::Instant> {
        self.upload.next_deadline()
    }

    pub(super) fn maintain_upload_storage(&mut self, now: std::time::Instant) {
        self.upload.maintain(now);
    }

    pub(super) fn mark_cursor_stale(&mut self) {
        self.ui.mark_cursor_stale();
    }

    pub(super) fn ensure_cursor_resource(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        cursor_image: &CompositorCursorImage,
    ) -> RendererResult<()> {
        self.ui
            .ensure_cursor_resource(gl, egl, egl_display, cursor_image, &mut self.upload)
    }

    pub(super) fn ensure_frame_resources(&mut self, gl: &glow::Context) -> RendererResult<()> {
        self.ui.ensure_frame_resources(gl, &mut self.upload)
    }

    pub(super) fn ensure_decoration_resources<'a, I>(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        instances: I,
        special_workspace_dim: compositor::SpecialWorkspaceDim,
        window_shadow_style: Option<oblivion_one::window_shadows::WindowShadowStyle>,
    ) -> RendererResult<()>
    where
        I: IntoIterator<Item = &'a compositor::DecorationRenderInstance>,
    {
        self.ui.ensure_decoration_resources(
            gl,
            egl,
            egl_display,
            instances,
            special_workspace_dim,
            window_shadow_style,
            &mut self.upload,
        )
    }

    pub(super) fn capture_snapshot(&self) -> RendererResourceCaptureSnapshot {
        RendererResourceCaptureSnapshot {
            failed_surface_generations: self.dmabuf.failed_surface_generations.clone(),
        }
    }

    pub(super) fn restore_capture_snapshot(&mut self, snapshot: RendererResourceCaptureSnapshot) {
        self.dmabuf.failed_surface_generations = snapshot.failed_surface_generations;
    }

    pub(super) fn destroy(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
    ) {
        #[cfg(feature = "vulkan-yuv")]
        if let Some(bridge) = self.yuv_vulkan.take() {
            bridge.destroy(gl, egl, egl_display);
        }
        #[cfg(feature = "vulkan-yuv")]
        if let Some(store) = self.yuv_external.take() {
            store.destroy(gl, egl, egl_display);
        }
        self.resize_morphs.destroy(gl);
        self.ui.destroy_cursor(gl, egl, egl_display);
        #[cfg(feature = "wallpaper-runtime")]
        if let Some(resource)=self.static_image.take() { image::destroy_image_resource(gl,egl,egl_display,resource); }
        self.ui.destroy_frames(gl, egl, egl_display);
        self.ui.destroy_decorations(gl, egl, egl_display);
        if let Some(store) = self.rgb_color.take() {
            store.destroy(gl);
        }
        self.surfaces.destroy_all(gl, egl, egl_display);
        self.dmabuf.destroy_all(gl, egl, egl_display);
    }

    #[cfg(all(test, feature = "vulkan-yuv-qualification"))]
    pub(super) fn test_prepare_external_yuv(
        &mut self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        surface: &compositor::RenderableSurface,
    ) -> RendererResult<bool> {
        if self.yuv_external.is_none() {
            self.yuv_external = Some(Box::new(yuv_external::ExternalYuvStore::new(
                gl, egl, display,
            )?));
        }
        let store = self.yuv_external.as_mut().unwrap();
        if store.prepare(gl, egl, display, surface)? {
            return Ok(true);
        }
        store.test_wait_qualification();
        store.prepare(gl, egl, display, surface)
    }
    #[cfg(test)]
    pub(super) fn test_configure_texture(gl: &glow::Context) {
        image::configure_texture(gl);
    }

    #[cfg(test)]
    pub(super) fn test_install_surface_texture(&mut self, surface_id: u32, texture: glow::Texture) {
        self.surfaces.resources.insert(
            surface_id,
            EglSurfaceResource::Uploaded {
                image: image::EglImageResource {
                    texture,
                    size: (1, 1),
                    generation: 1,
                    egl_image: None,
                    telemetry: image::EglImageResourceTelemetry::Untracked,
                    bgra_storage: false,
                },
                shm_synced_commit: None,
            },
        );
    }

    #[cfg(test)]
    fn test_install_surface_image(&mut self, surface_id: u32, image: EglImageResource) {
        self.surfaces.resources.insert(
            surface_id,
            EglSurfaceResource::Uploaded {
                image,
                shm_synced_commit: None,
            },
        );
    }

    #[cfg(test)]
    pub(super) fn test_create_surface_texture(
        &mut self,
        gl: &glow::Context,
        surface_id: u32,
        width: u32,
        height: u32,
        rgba: Option<&[u8]>,
    ) -> RendererResult<glow::Texture> {
        let image = image::create_uploaded_resource(
            gl,
            width,
            height,
            crate::gpu_residency::GpuResourceClass::ShmUploadTextureBacking,
        )?;
        if let Some(rgba) = rgba {
            image::write_rgba_bytes_to_resource(
                gl,
                &image,
                oblivion_one::compositor::SurfaceDamageRect::full(width, height),
                rgba,
            );
        }
        let texture = image.texture;
        self.test_install_surface_image(surface_id, image);
        Ok(texture)
    }

    #[cfg(test)]
    fn test_install_decoration_image(
        &mut self,
        key: DecorationResourceKey,
        image: EglImageResource,
    ) {
        self.ui.decorations.insert(key, image);
    }

    #[cfg(test)]
    pub(super) fn test_create_decoration_texture(
        &mut self,
        gl: &glow::Context,
        layer: EglDrawLayer,
        width: u32,
        height: u32,
        rgba: Option<&[u8]>,
    ) -> RendererResult<glow::Texture> {
        let image = image::create_uploaded_resource(
            gl,
            width,
            height,
            crate::gpu_residency::GpuResourceClass::UiTextureBacking,
        )?;
        if let Some(rgba) = rgba {
            image::write_rgba_bytes_to_resource(
                gl,
                &image,
                oblivion_one::compositor::SurfaceDamageRect::full(width, height),
                rgba,
            );
        }
        let key = match layer {
            EglDrawLayer::SolidRgba(color) => DecorationResourceKey::Solid(color),
            EglDrawLayer::DecorationAsset(asset_id) => DecorationResourceKey::Asset(asset_id),
            _ => panic!("test texture helper requires a decoration draw layer"),
        };
        let texture = image.texture;
        self.test_install_decoration_image(key, image);
        Ok(texture)
    }

    #[cfg(test)]
    pub(super) fn test_write_surface_rgba(
        &self,
        gl: &glow::Context,
        surface_id: u32,
        rect: oblivion_one::compositor::SurfaceDamageRect,
        rgba: &[u8],
    ) -> usize {
        let resource = self
            .surfaces
            .resources
            .get(&surface_id)
            .expect("test surface texture exists");
        let EglSurfaceResource::Uploaded { image, .. } = resource else {
            panic!("test surface resource is an uploaded image");
        };
        image::write_rgba_bytes_to_resource(gl, image, rect, rgba)
    }

    #[cfg(test)]
    pub(super) fn test_install_frame_texture(
        &mut self,
        color: compositor::ServerFrameColor,
        texture: glow::Texture,
    ) {
        self.ui.test_install_frame_texture(color, texture);
    }

    #[cfg(test)]
    pub(super) fn test_install_decoration_texture(
        &mut self,
        layer: EglDrawLayer,
        texture: glow::Texture,
    ) {
        self.ui.test_install_decoration_texture(layer, texture);
    }

    #[cfg(test)]
    pub(super) fn test_install_cursor_texture(&mut self, texture: glow::Texture) {
        self.ui.test_install_cursor_texture(texture);
    }

    #[cfg(test)]
    pub(super) fn test_set_failed_surface_generation(&mut self, surface_id: u32, generation: u64) {
        self.dmabuf
            .failed_surface_generations
            .insert(surface_id, generation);
    }

    #[cfg(test)]
    pub(super) fn test_failed_surface_generation(&self, surface_id: u32) -> Option<u64> {
        self.dmabuf
            .failed_surface_generations
            .get(&surface_id)
            .copied()
    }

    #[cfg(test)]
    pub(super) fn test_insert_dmabuf_registry_texture(
        &mut self,
        key: oblivion_one::render_backend::buffer::DmabufImageKey,
        texture: glow::Texture,
        buffer_lifetime: oblivion_one::render_backend::buffer::WeakBufferIdentity,
    ) {
        self.dmabuf
            .test_insert_texture(key, texture, buffer_lifetime);
    }

    #[cfg(test)]
    pub(super) fn test_dmabuf_registry_entry_count(&self) -> usize {
        self.dmabuf.registry_entry_count()
    }

    #[cfg(test)]
    pub(super) fn test_surface_resource_identity(&self, surface_id: u32) -> Option<usize> {
        self.surfaces
            .resources
            .get(&surface_id)
            .map(|resource| std::ptr::from_ref(resource) as usize)
    }
}

pub(super) struct RendererResourceCaptureSnapshot {
    failed_surface_generations: HashMap<u32, u64>,
}

pub(super) struct ResourceTelemetry<'a> {
    frame_stats: &'a mut GlesSceneFrameStats,
}

impl<'a> ResourceTelemetry<'a> {
    pub(super) fn new(frame_stats: &'a mut GlesSceneFrameStats) -> Self {
        Self { frame_stats }
    }

    pub(super) fn shm_upload_bytes(&mut self, bytes: usize) {
        self.frame_stats.shm_upload_bytes = self.frame_stats.shm_upload_bytes.saturating_add(bytes);
    }

    pub(super) fn shm_full_resync(&mut self) {
        self.frame_stats.shm_full_resyncs = self.frame_stats.shm_full_resyncs.saturating_add(1);
    }

    pub(super) fn dmabuf_imported(&mut self) {
        self.frame_stats.dmabuf_imports = self.frame_stats.dmabuf_imports.saturating_add(1);
    }

    pub(super) fn dmabuf_current_resource_reuse(&mut self) {
        self.frame_stats.dmabuf_current_resource_reuses = self
            .frame_stats
            .dmabuf_current_resource_reuses
            .saturating_add(1);
    }

    pub(super) fn dmabuf_reuse(&mut self) {
        self.frame_stats.dmabuf_reuses = self.frame_stats.dmabuf_reuses.saturating_add(1);
    }

    pub(super) fn dmabuf_import_failure(&mut self) {
        self.frame_stats.dmabuf_import_failures =
            self.frame_stats.dmabuf_import_failures.saturating_add(1);
    }

    pub(super) fn dmabuf_registry_hit(&mut self) {
        self.frame_stats.dmabuf_registry_hits =
            self.frame_stats.dmabuf_registry_hits.saturating_add(1);
    }

    pub(super) fn dmabuf_registry_miss(&mut self) {
        self.frame_stats.dmabuf_registry_misses =
            self.frame_stats.dmabuf_registry_misses.saturating_add(1);
    }

    pub(super) fn dmabuf_registry_insertion(&mut self) {
        self.frame_stats.dmabuf_registry_insertions = self
            .frame_stats
            .dmabuf_registry_insertions
            .saturating_add(1);
    }

    pub(super) fn dmabuf_registry_dead_lifetime_eviction(&mut self) {
        self.frame_stats.dmabuf_registry_dead_lifetime_evictions = self
            .frame_stats
            .dmabuf_registry_dead_lifetime_evictions
            .saturating_add(1);
    }

    pub(super) fn publish_dmabuf_registry_metrics(
        &mut self,
        active_surface_bindings: usize,
        registry_entries: usize,
        resident_known_logical_bytes: u64,
    ) {
        self.frame_stats.dmabuf_active_surface_bindings = active_surface_bindings;
        self.frame_stats.dmabuf_registry_entries = registry_entries;
        self.frame_stats.dmabuf_registry_known_logical_bytes = resident_known_logical_bytes;
    }

    pub(super) fn publish_client_import_residency(
        &mut self,
        summary: crate::gpu_residency::GpuResidencyDomainSnapshot,
    ) {
        self.frame_stats.gpu_residency.client_import = summary;
        self.frame_stats
            .gpu_residency
            .client_import_observation_available = true;
    }

    pub(super) fn publish_renderer_dmabuf_registry_diagnostics(
        &mut self,
        diagnostics: crate::gpu_residency::RendererDmabufRegistryDiagnostics,
    ) {
        self.frame_stats.gpu_residency.renderer_dmabuf_registry = diagnostics;
        self.frame_stats
            .gpu_residency
            .client_import_observation_available = true;
    }
}
