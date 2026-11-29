use super::{
    RenderBackendProfile, RenderCapability,
    buffer::{BufferSize, DmabufBufferHandle, DrmFormat, DrmModifier},
};
use std::os::fd::AsRawFd;

pub const EGL_NONE: usize = 0x3038;
pub const EGL_HEIGHT: usize = 0x3056;
pub const EGL_WIDTH: usize = 0x3057;
pub const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
pub const EGL_LINUX_DRM_FOURCC_EXT: usize = 0x3271;
pub const EGL_DMA_BUF_PLANE0_FD_EXT: usize = 0x3272;
pub const EGL_DMA_BUF_PLANE0_OFFSET_EXT: usize = 0x3273;
pub const EGL_DMA_BUF_PLANE0_PITCH_EXT: usize = 0x3274;
pub const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: usize = 0x3443;
pub const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: usize = 0x3444;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EglYuvMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EglYuvRange {
    Full,
    Limited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EglChromaSiting {
    Cosited,
    Midpoint,
}

/// Explicit EGL_EXT_image_dma_buf_import hints. They are not a proof that
/// the driver performs the requested conversion; callers must qualify the
/// actual imported pixels. EGL cannot express H.273 chroma types 4 and 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EglYuvImportHints {
    pub matrix: EglYuvMatrix,
    pub range: EglYuvRange,
    pub horizontal: EglChromaSiting,
    pub vertical: EglChromaSiting,
}

impl EglYuvImportHints {
    fn attributes(self) -> [usize; 8] {
        let siting = |value| match value {
            EglChromaSiting::Cosited => 0x3284,
            EglChromaSiting::Midpoint => 0x3285,
        };
        [
            0x327B,
            match self.matrix {
                EglYuvMatrix::Bt601 => 0x327F,
                EglYuvMatrix::Bt709 => 0x3280,
                EglYuvMatrix::Bt2020 => 0x3281,
            },
            0x327C,
            match self.range {
                EglYuvRange::Full => 0x3282,
                EglYuvRange::Limited => 0x3283,
            },
            0x327D,
            siting(self.horizontal),
            0x327E,
            siting(self.vertical),
        ]
    }
}

const EGL_DMA_BUF_PLANE_FD_EXT: [usize; 4] = [EGL_DMA_BUF_PLANE0_FD_EXT, 0x3275, 0x3278, 0x3440];
const EGL_DMA_BUF_PLANE_OFFSET_EXT: [usize; 4] =
    [EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0x3276, 0x3279, 0x3441];
const EGL_DMA_BUF_PLANE_PITCH_EXT: [usize; 4] =
    [EGL_DMA_BUF_PLANE0_PITCH_EXT, 0x3277, 0x327a, 0x3442];
const EGL_DMA_BUF_PLANE_MODIFIER_LO_EXT: [usize; 4] =
    [EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, 0x3445, 0x3447, 0x3449];
const EGL_DMA_BUF_PLANE_MODIFIER_HI_EXT: [usize; 4] =
    [EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, 0x3446, 0x3448, 0x344a];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EglGlesImportPlan {
    profile: RenderBackendProfile,
    dmabuf_feedback: EglGlesDmabufFeedback,
}

impl EglGlesImportPlan {
    pub fn from_profile(profile: RenderBackendProfile) -> Self {
        Self::with_dmabuf_feedback(profile, EglGlesDmabufFeedback::linear_argb_xrgb())
    }

    pub const fn with_dmabuf_feedback(
        profile: RenderBackendProfile,
        dmabuf_feedback: EglGlesDmabufFeedback,
    ) -> Self {
        Self {
            profile,
            dmabuf_feedback,
        }
    }

    pub fn accepts_dmabuf_buffers(&self) -> bool {
        self.profile
            .supports(RenderCapability::ModifierAwareDmabufImport)
    }

    pub fn requires_dmabuf_feedback(&self) -> bool {
        self.profile.supports(RenderCapability::DmabufFeedback)
    }

    pub fn requires_cpu_pixels_for_import(&self) -> bool {
        !self.accepts_dmabuf_buffers()
    }

    pub fn import_candidate_for(
        &self,
        handle: &DmabufBufferHandle,
    ) -> Result<EglGlesImportCandidate, EglGlesImportError> {
        self.require_capability(RenderCapability::ModifierAwareDmabufImport)?;
        self.require_capability(RenderCapability::DmabufFeedback)?;

        let modifier = handle
            .planes()
            .first()
            .map(|plane| plane.descriptor().modifier)
            .ok_or(EglGlesImportError::InvalidPlaneSet)?;
        let format = handle.format();
        if !self.dmabuf_feedback.advertises(format, modifier) {
            return Err(EglGlesImportError::UnsupportedFormatModifier { format, modifier });
        }

        Ok(EglGlesImportCandidate {
            size: handle.size(),
            format,
            modifier,
            plane_count: handle.planes().len(),
        })
    }

    fn require_capability(&self, capability: RenderCapability) -> Result<(), EglGlesImportError> {
        if self.profile.supports(capability) {
            Ok(())
        } else {
            Err(EglGlesImportError::MissingCapability(capability))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EglGlesDmabufFeedback {
    formats: Vec<EglGlesDmabufFormat>,
    scanout_formats: Vec<EglGlesDmabufFormat>,
    format_table_formats: Vec<EglGlesDmabufFormat>,
}

impl Default for EglGlesDmabufFeedback {
    fn default() -> Self {
        Self::renderer_default()
    }
}

impl EglGlesDmabufFeedback {
    pub const fn new(formats: Vec<EglGlesDmabufFormat>) -> Self {
        Self {
            format_table_formats: Vec::new(),
            formats,
            scanout_formats: Vec::new(),
        }
    }

    pub fn renderer_default() -> Self {
        Self::from_formats([
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::INVALID),
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::INVALID),
        ])
    }

    pub fn linear_argb_xrgb() -> Self {
        Self::from_formats([
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::LINEAR),
        ])
    }

    pub fn from_formats(formats: impl IntoIterator<Item = EglGlesDmabufFormat>) -> Self {
        let mut formats = formats.into_iter().collect::<Vec<_>>();
        formats.sort_unstable_by_key(|format| (format.format.as_fourcc(), format.modifier.0));
        formats.dedup_by_key(|format| (format.format.as_fourcc(), format.modifier.0));
        Self {
            format_table_formats: formats.clone(),
            formats,
            scanout_formats: Vec::new(),
        }
    }

    pub fn from_preferred_formats(formats: impl IntoIterator<Item = EglGlesDmabufFormat>) -> Self {
        let mut unique_formats = Vec::new();
        for format in formats {
            if unique_formats.iter().any(|existing: &EglGlesDmabufFormat| {
                existing.format == format.format && existing.modifier == format.modifier
            }) {
                continue;
            }
            unique_formats.push(format);
        }
        Self {
            format_table_formats: unique_formats.clone(),
            formats: unique_formats,
            scanout_formats: Vec::new(),
        }
    }

    pub fn from_table_and_tranche_formats(
        format_table_formats: impl IntoIterator<Item = EglGlesDmabufFormat>,
        tranche_formats: impl IntoIterator<Item = EglGlesDmabufFormat>,
    ) -> Self {
        let format_table_formats = unique_dmabuf_formats(format_table_formats);
        let formats = unique_dmabuf_formats(tranche_formats);
        Self {
            format_table_formats,
            formats,
            scanout_formats: Vec::new(),
        }
    }

    pub fn with_scanout_tranche(
        scanout_formats: impl IntoIterator<Item = EglGlesDmabufFormat>,
        render_formats: impl IntoIterator<Item = EglGlesDmabufFormat>,
    ) -> Self {
        let scanout_formats = unique_dmabuf_formats(scanout_formats);
        let formats = unique_dmabuf_formats(render_formats);
        let format_table_formats = unique_dmabuf_formats(
            scanout_formats
                .iter()
                .copied()
                .chain(formats.iter().copied()),
        );
        Self {
            formats,
            scanout_formats,
            format_table_formats,
        }
    }

    pub fn supports(&self, format: DrmFormat, modifier: DrmModifier) -> bool {
        self.formats
            .iter()
            .any(|supported| supported.format == format && supported.modifier == modifier)
    }

    pub fn advertises(&self, format: DrmFormat, modifier: DrmModifier) -> bool {
        self.format_table_formats()
            .iter()
            .any(|supported| supported.format == format && supported.modifier == modifier)
    }

    pub fn formats(&self) -> &[EglGlesDmabufFormat] {
        &self.formats
    }

    pub fn scanout_formats(&self) -> &[EglGlesDmabufFormat] {
        &self.scanout_formats
    }

    pub fn format_table_formats(&self) -> &[EglGlesDmabufFormat] {
        if self.format_table_formats.is_empty() {
            &self.formats
        } else {
            &self.format_table_formats
        }
    }
}

fn unique_dmabuf_formats(
    formats: impl IntoIterator<Item = EglGlesDmabufFormat>,
) -> Vec<EglGlesDmabufFormat> {
    let mut unique_formats = Vec::new();
    for format in formats {
        if unique_formats.iter().any(|existing: &EglGlesDmabufFormat| {
            existing.format == format.format && existing.modifier == format.modifier
        }) {
            continue;
        }
        unique_formats.push(format);
    }
    unique_formats
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EglGlesDmabufFormat {
    pub format: DrmFormat,
    pub modifier: DrmModifier,
}

impl EglGlesDmabufFormat {
    pub const fn new(format: DrmFormat, modifier: DrmModifier) -> Self {
        Self { format, modifier }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EglGlesImportCandidate {
    size: BufferSize,
    format: DrmFormat,
    modifier: DrmModifier,
    plane_count: usize,
}

impl EglGlesImportCandidate {
    pub const fn size(&self) -> BufferSize {
        self.size
    }

    pub const fn format(&self) -> DrmFormat {
        self.format
    }

    pub const fn modifier(&self) -> DrmModifier {
        self.modifier
    }

    pub const fn plane_count(&self) -> usize {
        self.plane_count
    }

    pub const fn requires_cpu_pixels(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EglGlesDmabufImportAttributes {
    attributes: Vec<usize>,
}

impl EglGlesDmabufImportAttributes {
    pub fn from_handle(handle: &DmabufBufferHandle) -> Result<Self, EglGlesImportError> {
        let planes = handle.planes();
        if planes.is_empty() || planes.len() > EGL_DMA_BUF_PLANE_FD_EXT.len() {
            return Err(EglGlesImportError::InvalidPlaneSet);
        }

        let size = handle.size();
        let mut attributes = Vec::with_capacity(6 + planes.len() * 10 + 1);
        attributes.extend_from_slice(&[
            EGL_WIDTH,
            size.width as usize,
            EGL_HEIGHT,
            size.height as usize,
            EGL_LINUX_DRM_FOURCC_EXT,
            handle.format().as_fourcc() as usize,
        ]);

        for (expected_index, plane) in planes.iter().enumerate() {
            let descriptor = plane.descriptor();
            let plane_index = usize::try_from(descriptor.plane_index)
                .map_err(|_| EglGlesImportError::InvalidPlaneSet)?;
            if plane_index != expected_index {
                return Err(EglGlesImportError::InvalidPlaneSet);
            }

            attributes.extend_from_slice(&[
                EGL_DMA_BUF_PLANE_FD_EXT[plane_index],
                plane.fd().as_raw_fd() as usize,
                EGL_DMA_BUF_PLANE_OFFSET_EXT[plane_index],
                descriptor.offset as usize,
                EGL_DMA_BUF_PLANE_PITCH_EXT[plane_index],
                descriptor.stride as usize,
            ]);
            if descriptor.modifier != DrmModifier::INVALID {
                let modifier = descriptor.modifier.0;
                attributes.extend_from_slice(&[
                    EGL_DMA_BUF_PLANE_MODIFIER_LO_EXT[plane_index],
                    modifier as u32 as usize,
                    EGL_DMA_BUF_PLANE_MODIFIER_HI_EXT[plane_index],
                    (modifier >> 32) as usize,
                ]);
            }
        }

        attributes.push(EGL_NONE);
        Ok(Self { attributes })
    }

    /// Reinterpret one plane of an explicitly linear NV12/P010 buffer as
    /// normalized R/RG. Never reinterpret implicit or tiled layouts: their
    /// plane format/modifier semantics need not match a standalone RGB plane.
    pub fn from_linear_yuv_plane(
        handle: &DmabufBufferHandle,
        plane_index: usize,
    ) -> Result<Self, EglGlesImportError> {
        use super::yuv::Yuv420Format;
        let format = Yuv420Format::from_fourcc(handle.format().as_fourcc())
            .ok_or(EglGlesImportError::InvalidYuvRepresentation)?;
        if handle.planes().len() != 2
            || plane_index > 1
            || handle
                .planes()
                .iter()
                .any(|p| p.descriptor().modifier != DrmModifier::LINEAR)
        {
            return Err(EglGlesImportError::InvalidYuvRepresentation);
        }
        let size = if plane_index == 0 {
            handle.size()
        } else {
            Yuv420Format::chroma_size(handle.size())
        };
        let (fourcc, bytes_per_texel) = match (format, plane_index) {
            (Yuv420Format::Nv12, 0) => (u32::from_le_bytes(*b"R8  "), 1),
            (Yuv420Format::Nv12, _) => (u32::from_le_bytes(*b"GR88"), 2),
            (Yuv420Format::P010, 0) => (u32::from_le_bytes(*b"R16 "), 2),
            (Yuv420Format::P010, _) => (u32::from_le_bytes(*b"GR32"), 4),
        };
        let plane = &handle.planes()[plane_index];
        let d = plane.descriptor();
        if d.plane_index as usize != plane_index
            || size
                .width
                .checked_mul(bytes_per_texel)
                .is_none_or(|row| row > d.stride)
            || d.offset % bytes_per_texel != 0
            || d.stride % bytes_per_texel != 0
        {
            return Err(EglGlesImportError::InvalidYuvRepresentation);
        }
        Ok(Self {
            attributes: vec![
                EGL_WIDTH,
                size.width as usize,
                EGL_HEIGHT,
                size.height as usize,
                EGL_LINUX_DRM_FOURCC_EXT,
                fourcc as usize,
                EGL_DMA_BUF_PLANE0_FD_EXT,
                plane.fd().as_raw_fd() as usize,
                EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                d.offset as usize,
                EGL_DMA_BUF_PLANE0_PITCH_EXT,
                d.stride as usize,
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                0,
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
                0,
                EGL_NONE,
            ],
        })
    }

    pub fn from_yuv_handle(
        handle: &DmabufBufferHandle,
        hints: EglYuvImportHints,
    ) -> Result<Self, EglGlesImportError> {
        // Only explicit known 4:2:0 semiplanar formats here. RGB and unknown
        // formats must keep the legacy import path.
        if !matches!(
            &handle.format().as_fourcc().to_le_bytes(),
            b"NV12" | b"NV21" | b"P010" | b"P012" | b"P016"
        ) || handle.planes().len() != 2
        {
            return Err(EglGlesImportError::InvalidYuvRepresentation);
        }
        let mut result = Self::from_handle(handle)?;
        result.attributes.pop();
        result.attributes.extend_from_slice(&hints.attributes());
        result.attributes.push(EGL_NONE);
        Ok(result)
    }

    pub fn as_slice(&self) -> &[usize] {
        &self.attributes
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EglGlesImportError {
    MissingCapability(RenderCapability),
    UnsupportedFormatModifier {
        format: DrmFormat,
        modifier: DrmModifier,
    },
    InvalidPlaneSet,
    InvalidYuvRepresentation,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_backend::buffer::{
        BufferSize, DmabufBufferHandle, DmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
    };
    use crate::render_backend::{RenderBackendProfile, RenderCapability};
    use std::{fs::File, os::fd::AsRawFd};

    #[test]
    fn yuv420_linear_plane_import_attributes_use_original_layout_and_reject_tiling() {
        for (format, fourccs) in [
            (*b"NV12", [*b"R8  ", *b"GR88"]),
            (*b"P010", [*b"R16 ", *b"GR32"]),
        ] {
            let format = DrmFormat::from_fourcc(u32::from_le_bytes(format));
            let handle =
                dmabuf_handle_with_modifiers(format, &[DrmModifier::LINEAR, DrmModifier::LINEAR]);
            for (i, fourcc) in fourccs.into_iter().enumerate() {
                let a = EglGlesDmabufImportAttributes::from_linear_yuv_plane(&handle, i).unwrap();
                let plane = &handle.planes()[i];
                assert_eq!(a.as_slice()[1], if i == 0 { 2 } else { 1 });
                assert_eq!(a.as_slice()[3], if i == 0 { 2 } else { 1 });
                assert_eq!(a.as_slice()[5], u32::from_le_bytes(fourcc) as usize);
                assert_eq!(a.as_slice()[7], plane.fd().as_raw_fd() as usize);
                assert_eq!(a.as_slice()[9], plane.descriptor().offset as usize);
                assert_eq!(a.as_slice()[11], plane.descriptor().stride as usize);
            }
            let implicit =
                dmabuf_handle_with_modifiers(format, &[DrmModifier::INVALID, DrmModifier::INVALID]);
            assert!(matches!(
                EglGlesDmabufImportAttributes::from_linear_yuv_plane(&implicit, 0),
                Err(EglGlesImportError::InvalidYuvRepresentation)
            ));
        }
    }

    #[test]
    fn color_representation_egl_yuv_hints_encode_matrix_range_and_siting() {
        for (matrix, expected) in [
            (EglYuvMatrix::Bt601, 0x327F),
            (EglYuvMatrix::Bt709, 0x3280),
            (EglYuvMatrix::Bt2020, 0x3281),
        ] {
            let hints = EglYuvImportHints {
                matrix,
                range: EglYuvRange::Limited,
                horizontal: EglChromaSiting::Cosited,
                vertical: EglChromaSiting::Midpoint,
            };
            assert_eq!(
                hints.attributes(),
                [
                    0x327B, expected, 0x327C, 0x3283, 0x327D, 0x3284, 0x327E, 0x3285
                ]
            );
            let rgb = dmabuf_handle(DrmFormat::Argb8888, DrmModifier::LINEAR);
            assert!(matches!(
                EglGlesDmabufImportAttributes::from_yuv_handle(&rgb, hints),
                Err(EglGlesImportError::InvalidYuvRepresentation)
            ));
        }
    }

    #[test]
    fn egl_gles_import_plan_builds_candidate_for_supported_argb_linear_dmabuf() {
        let plan = EglGlesImportPlan::with_dmabuf_feedback(
            RenderBackendProfile::egl_gles(),
            EglGlesDmabufFeedback::new(vec![EglGlesDmabufFormat::new(
                DrmFormat::Argb8888,
                DrmModifier::LINEAR,
            )]),
        );
        let handle = dmabuf_handle(DrmFormat::Argb8888, DrmModifier::LINEAR);

        let candidate = plan.import_candidate_for(&handle).unwrap();

        assert_eq!(candidate.size(), BufferSize::new(2, 2).unwrap());
        assert_eq!(candidate.format(), DrmFormat::Argb8888);
        assert_eq!(candidate.modifier(), DrmModifier::LINEAR);
        assert_eq!(candidate.plane_count(), 1);
        assert!(!candidate.requires_cpu_pixels());
    }

    #[test]
    fn egl_gles_import_plan_rejects_unsupported_modifier() {
        let unsupported_modifier = DrmModifier(0x0100_0000_0000_0002);
        let plan = EglGlesImportPlan::with_dmabuf_feedback(
            RenderBackendProfile::egl_gles(),
            EglGlesDmabufFeedback::new(vec![EglGlesDmabufFormat::new(
                DrmFormat::Argb8888,
                DrmModifier::LINEAR,
            )]),
        );
        let handle = dmabuf_handle(DrmFormat::Argb8888, unsupported_modifier);

        assert_eq!(
            plan.import_candidate_for(&handle),
            Err(EglGlesImportError::UnsupportedFormatModifier {
                format: DrmFormat::Argb8888,
                modifier: unsupported_modifier,
            })
        );
    }

    #[test]
    fn egl_gles_import_plan_rejects_profiles_without_dmabuf_import_capability() {
        let incomplete_profile = RenderBackendProfile {
            kind: super::super::RenderBackendKind::EglGles,
            preferred_api: super::super::GpuApi::GlGles,
            capabilities: &[
                RenderCapability::GpuComposition,
                RenderCapability::ShmImportFallback,
                RenderCapability::DamageTrackedShmUpload,
            ],
        };
        let plan = EglGlesImportPlan::with_dmabuf_feedback(
            incomplete_profile,
            EglGlesDmabufFeedback::linear_argb_xrgb(),
        );
        let handle = dmabuf_handle(DrmFormat::Argb8888, DrmModifier::LINEAR);

        assert_eq!(
            plan.import_candidate_for(&handle),
            Err(EglGlesImportError::MissingCapability(
                RenderCapability::ModifierAwareDmabufImport
            ))
        );
    }

    #[test]
    fn egl_gles_dmabuf_import_attributes_include_modifier_aware_plane_metadata() {
        let modifier = DrmModifier(0x0100_0000_0000_0002);
        let handle = dmabuf_handle(DrmFormat::Argb8888, modifier);

        let attributes = EglGlesDmabufImportAttributes::from_handle(&handle)
            .expect("single-plane ARGB dmabuf should produce EGL import attributes");

        assert_eq!(
            attributes.as_slice(),
            &[
                EGL_WIDTH,
                2,
                EGL_HEIGHT,
                2,
                EGL_LINUX_DRM_FOURCC_EXT,
                DrmFormat::ARGB8888_FOURCC as usize,
                EGL_DMA_BUF_PLANE0_FD_EXT,
                handle.planes()[0].fd().as_raw_fd() as usize,
                EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                0,
                EGL_DMA_BUF_PLANE0_PITCH_EXT,
                8,
                EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT,
                modifier.0 as u32 as usize,
                EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT,
                (modifier.0 >> 32) as usize,
                EGL_NONE,
            ]
        );
    }

    #[test]
    fn egl_gles_dmabuf_import_attributes_omit_implicit_modifier_metadata() {
        let handle = dmabuf_handle(DrmFormat::Argb8888, DrmModifier::INVALID);

        let attributes = EglGlesDmabufImportAttributes::from_handle(&handle)
            .expect("implicit single-plane ARGB dmabuf should produce EGL import attributes");

        assert_eq!(
            attributes.as_slice(),
            &[
                EGL_WIDTH,
                2,
                EGL_HEIGHT,
                2,
                EGL_LINUX_DRM_FOURCC_EXT,
                DrmFormat::ARGB8888_FOURCC as usize,
                EGL_DMA_BUF_PLANE0_FD_EXT,
                handle.planes()[0].fd().as_raw_fd() as usize,
                EGL_DMA_BUF_PLANE0_OFFSET_EXT,
                0,
                EGL_DMA_BUF_PLANE0_PITCH_EXT,
                8,
                EGL_NONE,
            ]
        );
    }

    #[test]
    fn egl_gles_dmabuf_import_attributes_keep_linear_modifier_metadata() {
        let handle = dmabuf_handle(DrmFormat::Argb8888, DrmModifier::LINEAR);

        let attributes = EglGlesDmabufImportAttributes::from_handle(&handle)
            .expect("explicit linear dmabuf should produce EGL import attributes");

        assert!(attributes.as_slice().windows(2).any(|pair| {
            pair[0] == EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT
                && pair[1] == DrmModifier::LINEAR.0 as usize
        }));
        assert!(
            attributes
                .as_slice()
                .windows(2)
                .any(|pair| pair[0] == EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT && pair[1] == 0)
        );
    }

    #[test]
    fn egl_gles_dmabuf_import_attributes_omit_implicit_metadata_for_all_planes() {
        let handle = dmabuf_handle_with_modifiers(
            DrmFormat::Argb8888,
            &[DrmModifier::INVALID, DrmModifier::INVALID],
        );

        let attributes = EglGlesDmabufImportAttributes::from_handle(&handle)
            .expect("implicit multi-plane dmabuf should produce EGL import attributes");

        assert!(
            attributes
                .as_slice()
                .iter()
                .all(|attribute| !EGL_DMA_BUF_PLANE_MODIFIER_LO_EXT.contains(attribute))
        );
        assert!(
            attributes
                .as_slice()
                .iter()
                .all(|attribute| !EGL_DMA_BUF_PLANE_MODIFIER_HI_EXT.contains(attribute))
        );
    }

    #[test]
    fn egl_gles_dmabuf_import_attributes_reject_empty_plane_sets() {
        let empty = DmabufBufferHandle::new(
            BufferSize::new(2, 2).unwrap(),
            DrmFormat::Argb8888,
            Vec::new(),
        );

        assert!(matches!(
            empty,
            Err(crate::render_backend::buffer::BufferValidationError::MissingPlane)
        ));
    }

    #[test]
    fn egl_gles_dmabuf_feedback_deduplicates_format_modifier_pairs() {
        let feedback = EglGlesDmabufFeedback::from_formats([
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::INVALID),
            EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::LINEAR),
            EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR),
        ]);

        assert_eq!(
            feedback.formats(),
            &[
                EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR),
                EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::INVALID),
                EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier::LINEAR),
            ]
        );
    }

    #[test]
    fn dmabuf_feedback_keeps_scanout_tranche_before_render_tranche_and_unions_table() {
        let scanout = EglGlesDmabufFormat::new(DrmFormat::Xrgb8888, DrmModifier(7));
        let render = EglGlesDmabufFormat::new(DrmFormat::Argb8888, DrmModifier::LINEAR);
        let feedback = EglGlesDmabufFeedback::with_scanout_tranche([scanout, scanout], [render]);

        assert_eq!(feedback.scanout_formats(), &[scanout]);
        assert_eq!(feedback.formats(), &[render]);
        assert_eq!(feedback.format_table_formats(), &[scanout, render]);
        assert!(!feedback.supports(DrmFormat::Xrgb8888, DrmModifier(7)));
        assert!(feedback.advertises(DrmFormat::Xrgb8888, DrmModifier(7)));
    }

    #[test]
    fn filtered_renderer_feedback_is_the_only_fallback_and_table_source() {
        let safe = EglGlesDmabufFormat::new(DrmFormat::Xbgr8888, DrmModifier(2));
        let unsafe_modifier = EglGlesDmabufFormat::new(DrmFormat::Xbgr8888, DrmModifier(3));
        let feedback = EglGlesDmabufFeedback::with_scanout_tranche([], [safe]);

        assert_eq!(feedback.formats(), &[safe]);
        assert_eq!(feedback.format_table_formats(), &[safe]);
        assert!(feedback.advertises(safe.format, safe.modifier));
        assert!(!feedback.advertises(unsafe_modifier.format, unsafe_modifier.modifier));
    }

    fn dmabuf_handle(format: DrmFormat, modifier: DrmModifier) -> DmabufBufferHandle {
        dmabuf_handle_with_modifiers(format, &[modifier])
    }

    fn dmabuf_handle_with_modifiers(
        format: DrmFormat,
        modifiers: &[DrmModifier],
    ) -> DmabufBufferHandle {
        DmabufBufferHandle::new(
            BufferSize::new(2, 2).unwrap(),
            format,
            modifiers
                .iter()
                .enumerate()
                .map(|(plane_index, modifier)| {
                    DmabufPlane::new(
                        File::open("/dev/null").unwrap().into(),
                        DmabufPlaneDescriptor {
                            plane_index: plane_index as u32,
                            offset: 0,
                            stride: 8,
                            modifier: *modifier,
                        },
                    )
                })
                .collect(),
        )
        .unwrap()
    }
}
