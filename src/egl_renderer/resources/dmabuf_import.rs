use std::{error::Error, io, ptr};

use glow::HasContext;
use khronos_egl as egl;
use oblivion_one::{
    compositor::RenderableSurface,
    render_backend::{
        buffer::{DrmModifier, dmabuf_logical_payload_bytes},
        egl_gles::{EGL_LINUX_DMA_BUF_EXT, EglGlesDmabufImportAttributes, EglGlesImportError},
    },
};

use super::super::{
    EglInstance, GlEglImageTargetTexture2DOes, RendererResult, native_egl_debug_enabled,
};
use super::ResourceTelemetry;
use super::image::{
    EglImageGuard, EglImageResource, EglImageResourceTelemetry, GlTextureGuard, configure_texture,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmabufImportGlStage {
    BeforeImageErrorDrain,
    ErrorDrain,
    TextureCreation,
    Bind,
    TextureConfiguration,
    ImageTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmabufImportFailureClass {
    BufferIncompatible,
    RendererFatal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmabufImportPath {
    Initial,
    Replacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DmabufImportRegistryState {
    Miss,
    Hit,
}

#[derive(Debug)]
pub(super) enum DmabufTextureImportError {
    InvalidAttributes(EglGlesImportError),
    EglImageCreation(egl::Error),
    TextureCreation(String),
    Gl {
        stage: DmabufImportGlStage,
        error: u32,
    },
}

impl DmabufTextureImportError {
    pub(super) fn classification(&self) -> DmabufImportFailureClass {
        match self {
            Self::InvalidAttributes(_) => DmabufImportFailureClass::BufferIncompatible,
            Self::EglImageCreation(
                egl::Error::BadAttribute
                | egl::Error::BadMatch
                | egl::Error::BadNativePixmap
                | egl::Error::BadParameter,
            ) => DmabufImportFailureClass::BufferIncompatible,
            Self::Gl {
                stage: DmabufImportGlStage::ImageTarget,
                error: glow::INVALID_OPERATION,
            } => DmabufImportFailureClass::BufferIncompatible,
            _ => DmabufImportFailureClass::RendererFatal,
        }
    }

    fn stage_name(&self) -> &'static str {
        match self {
            Self::InvalidAttributes(_) => "attributes",
            Self::EglImageCreation(_) => "egl_create_image",
            Self::TextureCreation(_) => "texture_creation",
            Self::Gl { stage, .. } => match stage {
                DmabufImportGlStage::BeforeImageErrorDrain => "before_image_error_drain",
                DmabufImportGlStage::ErrorDrain => "error_drain",
                DmabufImportGlStage::TextureCreation => "texture_creation",
                DmabufImportGlStage::Bind => "bind",
                DmabufImportGlStage::TextureConfiguration => "texture_configuration",
                DmabufImportGlStage::ImageTarget => "image_target",
            },
        }
    }

    fn error_code(&self) -> Option<u32> {
        match self {
            Self::EglImageCreation(error) => Some(error.native() as u32),
            Self::Gl { error, .. } => Some(*error),
            Self::InvalidAttributes(_) | Self::TextureCreation(_) => None,
        }
    }

    fn egl_image_created(&self) -> bool {
        match self {
            Self::Gl {
                stage: DmabufImportGlStage::BeforeImageErrorDrain,
                ..
            } => false,
            Self::TextureCreation(_) | Self::Gl { .. } => true,
            _ => false,
        }
    }
}

impl std::fmt::Display for DmabufTextureImportError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAttributes(error) => {
                write!(formatter, "invalid DMA-BUF import attributes: {error:?}")
            }
            Self::EglImageCreation(error) => write!(formatter, "eglCreateImage failed: {error}"),
            Self::TextureCreation(error) => write!(formatter, "texture creation failed: {error}"),
            Self::Gl { stage, error } => {
                write!(formatter, "GL {:?} failed with error 0x{error:04x}", stage)
            }
        }
    }
}

impl Error for DmabufTextureImportError {}

#[derive(Debug, Clone, Copy)]
pub(super) struct DmabufImportDiagnosticContext {
    pub(super) surface_id: u32,
    pub(super) generation: u64,
    pub(super) buffer_id: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) planes: usize,
    pub(super) path: DmabufImportPath,
    pub(super) registry: DmabufImportRegistryState,
}

impl DmabufImportDiagnosticContext {
    pub(super) fn from_surface(
        surface: &RenderableSurface,
        path: DmabufImportPath,
        registry: DmabufImportRegistryState,
    ) -> Option<Self> {
        let handle = surface.dmabuf_handle()?;
        let modifier = handle
            .planes()
            .first()
            .map(|plane| plane.descriptor().modifier.0)?;
        let size = handle.size();
        Some(Self {
            surface_id: surface.surface_id,
            generation: surface.generation,
            buffer_id: surface.buffer_id().get(),
            width: size.width,
            height: size.height,
            fourcc: handle.format().as_fourcc(),
            modifier,
            planes: handle.planes().len(),
            path,
            registry,
        })
    }
}

pub(super) fn log_dmabuf_import_context(
    context: DmabufImportDiagnosticContext,
    event: &'static str,
    stage: &'static str,
    egl_image_created: bool,
    error_code: Option<u32>,
    classification: &'static str,
) {
    let error_code = error_code.map_or_else(|| "none".to_owned(), |code| format!("0x{code:04x}"));
    eprintln!(
        "oblivion-one compositor: dmabuf {event}: surface={} generation={} buffer_id={} size={}x{} fourcc=0x{:08x} modifier=0x{:016x} implicit={} planes={} path={:?} registry={:?} egl_image={} stage={} gl_or_egl_error={} classification={classification}",
        context.surface_id,
        context.generation,
        context.buffer_id,
        context.width,
        context.height,
        context.fourcc,
        context.modifier,
        context.modifier == DrmModifier::INVALID.0,
        context.planes,
        context.path,
        context.registry,
        egl_image_created,
        stage,
        error_code,
    );
}

pub(super) fn settle_dmabuf_import_result<T>(
    result: RendererResult<T>,
    context: DmabufImportDiagnosticContext,
    telemetry: &mut ResourceTelemetry<'_>,
    failed_surface_generations: &mut std::collections::HashMap<u32, u64>,
) -> RendererResult<Option<T>> {
    match result {
        Ok(resource) => {
            failed_surface_generations.remove(&context.surface_id);
            if native_egl_debug_enabled() {
                log_dmabuf_import_context(
                    context,
                    "import_accepted",
                    "complete",
                    true,
                    None,
                    "success",
                );
            }
            Ok(Some(resource))
        }
        Err(error) => {
            let Some(import_error) = error.downcast_ref::<DmabufTextureImportError>() else {
                return Err(error);
            };
            let classification = import_error.classification();
            let should_log = failed_surface_generations
                .get(&context.surface_id)
                .is_none_or(|generation| *generation != context.generation);
            if should_log || classification == DmabufImportFailureClass::RendererFatal {
                log_dmabuf_import_context(
                    context,
                    "import_rejected",
                    import_error.stage_name(),
                    import_error.egl_image_created(),
                    import_error.error_code(),
                    match classification {
                        DmabufImportFailureClass::BufferIncompatible => "buffer_incompatible",
                        DmabufImportFailureClass::RendererFatal => "renderer_fatal",
                    },
                );
            }
            if classification == DmabufImportFailureClass::RendererFatal {
                return Err(error);
            }
            telemetry.dmabuf_import_failure();
            if should_log {
                failed_surface_generations.insert(context.surface_id, context.generation);
            }
            Ok(None)
        }
    }
}

fn drain_gl_errors(gl: &glow::Context) -> Result<Option<u32>, u32> {
    first_drained_gl_error(|| unsafe { gl.get_error() })
}

pub(super) fn first_drained_gl_error(
    mut next_error: impl FnMut() -> u32,
) -> Result<Option<u32>, u32> {
    let mut first_error = None;
    // A lost context or a faulty driver may not drain to NO_ERROR. Never
    // spin indefinitely on the render thread, and do not mask context loss
    // behind an earlier, potentially buffer-local error.
    for _ in 0..32 {
        let error = next_error();
        if error == glow::NO_ERROR {
            return Ok(first_error);
        }
        if matches!(error, glow::CONTEXT_LOST | glow::OUT_OF_MEMORY) {
            return Err(error);
        }
        first_error.get_or_insert(error);
    }
    // Keep the real error code; the ErrorDrain stage marks it as fatal.
    Err(first_error.expect("non-empty error stream"))
}

fn check_dmabuf_gl_stage(
    gl: &glow::Context,
    stage: DmabufImportGlStage,
) -> Result<(), DmabufTextureImportError> {
    match drain_gl_errors(gl) {
        Ok(None) => Ok(()),
        Ok(Some(error)) => Err(DmabufTextureImportError::Gl { stage, error }),
        Err(error) => Err(DmabufTextureImportError::Gl {
            stage: DmabufImportGlStage::ErrorDrain,
            error,
        }),
    }
}

pub(super) struct DmabufImporter {
    image_target_texture_2d: Option<GlEglImageTargetTexture2DOes>,
}

impl DmabufImporter {
    pub(super) const fn new(image_target_texture_2d: Option<GlEglImageTargetTexture2DOes>) -> Self {
        Self {
            image_target_texture_2d,
        }
    }

    pub(super) fn create_resource(
        &self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        handle: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
    ) -> RendererResult<EglImageResource> {
        let attributes = EglGlesDmabufImportAttributes::from_handle(handle)
            .map_err(DmabufTextureImportError::InvalidAttributes)?;
        self.create_resource_with_attributes(
            gl,
            egl,
            egl_display,
            handle,
            attributes,
            glow::TEXTURE_2D,
        )
    }

    #[cfg(feature = "vulkan-yuv")]
    pub(super) fn create_external_yuv_resource(
        &self,
        gl: &glow::Context,
        egl: &EglInstance,
        display: egl::Display,
        handle: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
        hints: oblivion_one::render_backend::egl_gles::EglYuvImportHints,
    ) -> RendererResult<EglImageResource> {
        let attributes = EglGlesDmabufImportAttributes::from_yuv_handle(handle, hints)
            .map_err(DmabufTextureImportError::InvalidAttributes)?;
        let previous = unsafe { gl.get_parameter_texture(0x8D67) };
        let result =
            self.create_resource_with_attributes(gl, egl, display, handle, attributes, 0x8D65);
        unsafe {
            gl.bind_texture(0x8D65, previous);
        }
        result
    }

    fn create_resource_with_attributes(
        &self,
        gl: &glow::Context,
        egl: &EglInstance,
        egl_display: egl::Display,
        handle: &oblivion_one::render_backend::buffer::DmabufBufferHandle,
        attributes: EglGlesDmabufImportAttributes,
        target: u32,
    ) -> RendererResult<EglImageResource> {
        let preexisting_gl_error =
            drain_gl_errors(gl).map_err(|error| DmabufTextureImportError::Gl {
                stage: DmabufImportGlStage::BeforeImageErrorDrain,
                error,
            })?;
        if native_egl_debug_enabled()
            && let Some(error) = preexisting_gl_error
        {
            eprintln!(
                "oblivion-one compositor: dmabuf import cleared preexisting GL error 0x{error:04x}"
            );
        }
        let Some(image_target_texture_2d) = self.image_target_texture_2d else {
            return Err(io::Error::other("GL_OES_EGL_image is unavailable").into());
        };
        let no_context = unsafe { egl::Context::from_ptr(egl::NO_CONTEXT) };
        let null_client_buffer = unsafe { egl::ClientBuffer::from_ptr(ptr::null_mut()) };
        let image = egl
            .create_image(
                egl_display,
                no_context,
                EGL_LINUX_DMA_BUF_EXT,
                null_client_buffer,
                attributes.as_slice(),
            )
            .map_err(DmabufTextureImportError::EglImageCreation)?;
        let image_guard = EglImageGuard::new(image, |image| {
            let _ = egl.destroy_image(egl_display, image);
        });
        let texture = unsafe {
            gl.create_texture()
                .map_err(|error| DmabufTextureImportError::TextureCreation(error.to_owned()))?
        };
        let texture = GlTextureGuard::new(
            gl,
            texture,
            crate::gpu_residency::GpuResourceClass::ImportedGlTextureView,
        );
        if let Err(error) = check_dmabuf_gl_stage(gl, DmabufImportGlStage::TextureCreation) {
            return Err(error.into());
        }
        unsafe {
            gl.bind_texture(target, Some(texture.texture()));
        }
        if let Err(error) = check_dmabuf_gl_stage(gl, DmabufImportGlStage::Bind) {
            return Err(error.into());
        }
        if target == glow::TEXTURE_2D {
            configure_texture(gl);
        } else {
            unsafe {
                gl.tex_parameter_i32(target, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
                gl.tex_parameter_i32(target, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            }
        }
        if let Err(error) = check_dmabuf_gl_stage(gl, DmabufImportGlStage::TextureConfiguration) {
            return Err(error.into());
        }
        unsafe {
            image_target_texture_2d(target, image_guard.image().as_ptr());
        }
        if let Err(error) = check_dmabuf_gl_stage(gl, DmabufImportGlStage::ImageTarget) {
            return Err(error.into());
        }

        let size = handle.size();
        let logical_bytes = dmabuf_logical_payload_bytes(handle.format(), size.width, size.height);
        crate::gpu_residency::record_gpu_resource_allocation(
            crate::gpu_residency::GpuResourceClass::RendererDmabufExternalBacking,
            logical_bytes,
        );
        Ok(EglImageResource {
            texture: texture.disarm(),
            size: (size.width, size.height),
            generation: 0,
            egl_image: Some(image_guard.disarm()),
            telemetry: EglImageResourceTelemetry::Imported { logical_bytes },
            bgra_storage: false,
        })
    }
}
