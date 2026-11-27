use std::io;

use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::compositor::{RenderableSurface, SurfaceDamageRect};

use super::super::{EglInstance, GlTexture, RendererResult};
use super::upload::UploadScratch;

#[derive(Debug, Clone, Copy)]
pub(super) enum EglImageResourceTelemetry {
    Uploaded {
        backing_class: crate::gpu_residency::GpuResourceClass,
        backing_bytes: u64,
    },
    Imported {
        logical_bytes: Option<u64>,
    },
    #[cfg(test)]
    Untracked,
}

pub(super) struct EglImageResource {
    pub(super) texture: GlTexture,
    pub(super) size: (u32, u32),
    pub(super) generation: u64,
    pub(super) egl_image: Option<egl::Image>,
    pub(super) telemetry: EglImageResourceTelemetry,
    /// Storage is `GL_BGRA_EXT`: ARGB8888 words upload as-is (little-endian
    /// ARGB8888 is B,G,R,A in memory), with no swizzle or packing copy.
    pub(super) bgra_storage: bool,
}

pub(super) struct GlTextureGuard<'a> {
    gl: &'a glow::Context,
    texture: Option<GlTexture>,
    class: crate::gpu_residency::GpuResourceClass,
}

impl<'a> GlTextureGuard<'a> {
    pub(super) fn new(
        gl: &'a glow::Context,
        texture: GlTexture,
        class: crate::gpu_residency::GpuResourceClass,
    ) -> Self {
        crate::gpu_residency::record_gpu_resource_allocation(class, None);
        Self {
            gl,
            texture: Some(texture),
            class,
        }
    }

    pub(super) fn texture(&self) -> GlTexture {
        self.texture.expect("GL texture guard must own a texture")
    }

    pub(super) fn disarm(mut self) -> GlTexture {
        self.texture
            .take()
            .expect("GL texture guard must own a texture")
    }
}

impl Drop for GlTextureGuard<'_> {
    fn drop(&mut self) {
        if let Some(texture) = self.texture.take() {
            unsafe { self.gl.delete_texture(texture) };
            crate::gpu_residency::record_gpu_resource_retirement(self.class, None);
        }
    }
}

pub(crate) struct EglImageGuard<F>
where
    F: FnMut(egl::Image),
{
    image: Option<egl::Image>,
    destroy: F,
}

impl<F> EglImageGuard<F>
where
    F: FnMut(egl::Image),
{
    pub(crate) fn new(image: egl::Image, destroy: F) -> Self {
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::ImportedEglImageView,
            None,
        );
        Self {
            image: Some(image),
            destroy,
        }
    }

    pub(crate) fn image(&self) -> egl::Image {
        self.image.expect("EGL image guard must own an image")
    }

    pub(crate) fn disarm(mut self) -> egl::Image {
        self.image
            .take()
            .expect("EGL image guard must own an image")
    }
}

impl<F> Drop for EglImageGuard<F>
where
    F: FnMut(egl::Image),
{
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            (self.destroy)(image);
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ImportedEglImageView,
                None,
            );
        }
    }
}

pub(super) fn create_uploaded_resource(
    gl: &glow::Context,
    width: u32,
    height: u32,
    backing_class: crate::gpu_residency::GpuResourceClass,
) -> RendererResult<EglImageResource> {
    create_uploaded_resource_with_storage(gl, width, height, backing_class, false)
}

/// Texture for ARGB8888 client pixels: BGRA storage when the driver has
/// `GL_EXT_texture_format_BGRA8888`, so uploads skip the RGBA swizzle.
pub(super) fn create_uploaded_argb_resource(
    gl: &glow::Context,
    width: u32,
    height: u32,
    backing_class: crate::gpu_residency::GpuResourceClass,
) -> RendererResult<EglImageResource> {
    create_uploaded_resource_with_storage(
        gl,
        width,
        height,
        backing_class,
        bgra_upload_supported(gl),
    )
}

fn bgra_upload_supported(gl: &glow::Context) -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        std::env::var_os("TYPHON_SHM_BGRA_UPLOAD").is_none_or(|value| value != "0")
            && gl
                .supported_extensions()
                .contains("GL_EXT_texture_format_BGRA8888")
    })
}

fn create_uploaded_resource_with_storage(
    gl: &glow::Context,
    width: u32,
    height: u32,
    backing_class: crate::gpu_residency::GpuResourceClass,
    bgra_storage: bool,
) -> RendererResult<EglImageResource> {
    let storage_format = if bgra_storage { glow::BGRA } else { glow::RGBA };
    let texture = unsafe { gl.create_texture().map_err(io::Error::other)? };
    let backing_bytes = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(4);
    crate::gpu_residency::record_gpu_resource_allocation(backing_class, Some(backing_bytes));
    crate::gpu_residency::record_gpu_resource_allocation(
        crate::gpu_residency::GpuResourceClass::GlTextureObject,
        None,
    );
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        configure_texture(gl);
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            storage_format as i32,
            width as i32,
            height as i32,
            0,
            storage_format,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
    }
    Ok(EglImageResource {
        texture,
        size: (width, height),
        generation: 0,
        egl_image: None,
        telemetry: EglImageResourceTelemetry::Uploaded {
            backing_class,
            backing_bytes,
        },
        bgra_storage,
    })
}

pub(super) fn write_surface_pixels_to_resource(
    gl: &glow::Context,
    resource: &EglImageResource,
    surface: &RenderableSurface,
    force_full_upload: bool,
    upload: &mut UploadScratch,
) -> usize {
    if force_full_upload
        || surface.damage.is_full()
        || surface
            .damage
            .covers_surface(surface.buffer_size().width, surface.buffer_size().height)
    {
        let Some(pixels) = surface.cpu_pixels() else {
            return 0;
        };
        let buffer_size = surface.buffer_size();
        return write_argb_pixels_to_resource(
            gl,
            resource,
            SurfaceDamageRect::full(buffer_size.width, buffer_size.height),
            pixels,
            upload,
        );
    }

    let buffer_size = surface.buffer_size();
    let mut uploaded_bytes = 0usize;
    for rect in surface
        .damage
        .clipped_rects(buffer_size.width, buffer_size.height)
    {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        if resource.bgra_storage {
            uploaded_bytes =
                uploaded_bytes.saturating_add(write_surface_rect_bgra(gl, resource, surface, rect));
            continue;
        }
        if !pack_surface_rect_rgba(surface, rect, &mut upload.rgba) {
            continue;
        }
        upload.note_conversion(std::time::Instant::now());
        uploaded_bytes = uploaded_bytes.saturating_add(write_rgba_bytes_to_resource(
            gl,
            resource,
            rect,
            &upload.rgba,
        ));
    }
    uploaded_bytes
}

pub(super) fn write_argb_pixels_to_resource(
    gl: &glow::Context,
    resource: &EglImageResource,
    rect: SurfaceDamageRect,
    pixels: &[u32],
    upload: &mut UploadScratch,
) -> usize {
    if resource.bgra_storage {
        return write_bgra_bytes_to_resource(gl, resource, rect, bytemuck::cast_slice(pixels), 0);
    }
    pack_argb_pixels_rgba(pixels, &mut upload.rgba);
    upload.note_conversion(std::time::Instant::now());
    write_rgba_bytes_to_resource(gl, resource, rect, &upload.rgba)
}

/// Uploads one damage rect straight out of the surface's ARGB8888 buffer:
/// `UNPACK_ROW_LENGTH` strides over the full surface rows, so nothing is
/// packed or swizzled on the CPU.
fn write_surface_rect_bgra(
    gl: &glow::Context,
    resource: &EglImageResource,
    surface: &RenderableSurface,
    rect: SurfaceDamageRect,
) -> usize {
    let Some(surface_pixels) = surface.cpu_pixels() else {
        return 0;
    };
    let surface_width = surface.buffer_size().width as usize;
    let rect_width = rect.width as usize;
    let rect_height = rect.height as usize;
    let Some(start) = (rect.y as usize)
        .checked_mul(surface_width)
        .and_then(|offset| offset.checked_add(rect.x as usize))
    else {
        return 0;
    };
    let Some(end) = (rect_height - 1)
        .checked_mul(surface_width)
        .and_then(|offset| offset.checked_add(start))
        .and_then(|offset| offset.checked_add(rect_width))
    else {
        return 0;
    };
    let Some(pixels) = surface_pixels.get(start..end) else {
        return 0;
    };
    let row_length = if surface_width == rect_width {
        0
    } else {
        surface_width as i32
    };
    write_bgra_bytes_to_resource(gl, resource, rect, bytemuck::cast_slice(pixels), row_length)
}

fn write_bgra_bytes_to_resource(
    gl: &glow::Context,
    resource: &EglImageResource,
    rect: SurfaceDamageRect,
    bgra: &[u8],
    row_length: i32,
) -> usize {
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(resource.texture));
        if row_length != 0 {
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, row_length);
        }
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            rect.x as i32,
            rect.y as i32,
            rect.width as i32,
            rect.height as i32,
            glow::BGRA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(bgra)),
        );
        if row_length != 0 {
            gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
        }
    }
    (rect.width as usize)
        .saturating_mul(rect.height as usize)
        .saturating_mul(4)
}

pub(super) fn write_rgba_bytes_to_resource(
    gl: &glow::Context,
    resource: &EglImageResource,
    rect: SurfaceDamageRect,
    rgba: &[u8],
) -> usize {
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(resource.texture));
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            rect.x as i32,
            rect.y as i32,
            rect.width as i32,
            rect.height as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(rgba)),
        );
    }
    (rect.width as usize)
        .saturating_mul(rect.height as usize)
        .saturating_mul(4)
}

pub(super) fn pack_argb_pixels_rgba(pixels: &[u32], output: &mut Vec<u8>) {
    output.resize(pixels.len().saturating_mul(4), 0);
    swizzle_argb_to_rgba(pixels, output);
}

/// ARGB8888 words to RGBA bytes. Written as whole-word lane math over exact
/// chunks so the loop has no bounds checks and vectorizes; the old per-byte
/// indexing cost ~2 ns per pixel, which made SHM uploads a top CPU cost.
#[inline]
fn swizzle_argb_to_rgba(pixels: &[u32], output: &mut [u8]) {
    for (out, &pixel) in output.chunks_exact_mut(4).zip(pixels) {
        let rgba = (pixel & 0xff00_ff00) | ((pixel >> 16) & 0xff) | ((pixel & 0xff) << 16);
        out.copy_from_slice(&rgba.to_le_bytes());
    }
}

fn pack_surface_rect_rgba(
    surface: &RenderableSurface,
    rect: SurfaceDamageRect,
    output: &mut Vec<u8>,
) -> bool {
    let Some(surface_pixels) = surface.cpu_pixels() else {
        return false;
    };
    let surface_width = surface.buffer_size().width as usize;
    let rect_x = rect.x as usize;
    let rect_y = rect.y as usize;
    let rect_width = rect.width as usize;
    let rect_height = rect.height as usize;

    output.resize(rect_width.saturating_mul(rect_height).saturating_mul(4), 0);
    let mut output_index = 0;
    for row_index in 0..rect_height {
        let Some(start) = (rect_y + row_index)
            .checked_mul(surface_width)
            .and_then(|row_start| row_start.checked_add(rect_x))
        else {
            output.clear();
            return false;
        };
        let Some(end) = start.checked_add(rect_width) else {
            output.clear();
            return false;
        };
        let Some(row) = surface_pixels.get(start..end) else {
            output.clear();
            return false;
        };
        let row_bytes = rect_width * 4;
        swizzle_argb_to_rgba(row, &mut output[output_index..output_index + row_bytes]);
        output_index += row_bytes;
    }
    true
}

pub(super) fn configure_texture(gl: &glow::Context) {
    unsafe {
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
    }
}

pub(super) fn destroy_image_resource(
    gl: &glow::Context,
    egl: &EglInstance,
    egl_display: egl::Display,
    resource: EglImageResource,
) {
    unsafe {
        gl.delete_texture(resource.texture);
    }
    match resource.telemetry {
        EglImageResourceTelemetry::Uploaded {
            backing_class,
            backing_bytes,
        } => {
            crate::gpu_residency::record_gpu_resource_retirement(
                backing_class,
                Some(backing_bytes),
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::GlTextureObject,
                None,
            );
        }
        EglImageResourceTelemetry::Imported { logical_bytes } => {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::RendererDmabufExternalBacking,
                logical_bytes,
            );
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ImportedGlTextureView,
                None,
            );
        }
        #[cfg(test)]
        EglImageResourceTelemetry::Untracked => {}
    }
    if let Some(image) = resource.egl_image {
        let _ = egl.destroy_image(egl_display, image);
        if matches!(
            resource.telemetry,
            EglImageResourceTelemetry::Imported { .. }
        ) {
            crate::gpu_residency::record_gpu_resource_retirement(
                crate::gpu_residency::GpuResourceClass::ImportedEglImageView,
                None,
            );
        }
    }
}
