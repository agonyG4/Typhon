//! RGB identity color representation. Never advertise YCbCr conversion
//! until the import and sampling path has been qualified for that matrix,
//! range and chroma location. The existing electrical-premultiplied RGB
//! pipeline already implements the supported representation.
use super::*;
use crate::render_backend::{
    egl_gles::{EglYuvMatrix, EglYuvRange},
    yuv::{Chroma420Location, Yuv420Conversion, Yuv420Format},
};
use std::sync::atomic::Ordering;
use wayland_protocols::wp::color_representation::v1::server::{
    wp_color_representation_manager_v1 as manager,
    wp_color_representation_surface_v1 as representation,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ColorFormat {
    Empty = 0,
    Rgb = 1,
    Other = 2,
    Nv12 = 3,
    P010 = 4,
}

fn dmabuf_color_format(format: DrmFormat) -> ColorFormat {
    if let Some(yuv) = Yuv420Format::from_fourcc(format.as_fourcc()) {
        return match yuv {
            Yuv420Format::Nv12 => ColorFormat::Nv12,
            Yuv420Format::P010 => ColorFormat::P010,
        };
    }
    // Explicit known RGB formats. Unknown formats are never assumed RGB.
    match &format.as_fourcc().to_le_bytes() {
        b"AR24" | b"XR24" | b"AB24" | b"XB24" | b"RA24" | b"RX24" | b"BA24" | b"BX24" | b"AR30"
        | b"XR30" | b"AB30" | b"XB30" | b"AR48" | b"XR48" | b"AB48" | b"XB48" | b"AR4H"
        | b"XR4H" | b"AB4H" | b"XB4H" | b"RG16" | b"BG16" | b"RG24" | b"BG24" => ColorFormat::Rgb,
        _ => ColorFormat::Other,
    }
}

#[derive(Debug, Clone, Default)]
struct Representation {
    // None is unset, not an explicit declaration of the default.
    electrical_alpha: bool,
    identity_full: bool,
    matrix_range: Option<(EglYuvMatrix, EglYuvRange)>,
    chroma_location: Option<representation::ChromaLocation>,
    author: Option<representation::WpColorRepresentationSurfaceV1>,
}

impl Representation {
    fn compatible(&self, format: ColorFormat) -> bool {
        match format {
            ColorFormat::Empty => true,
            ColorFormat::Rgb => self.chroma_location.is_none() && self.matrix_range.is_none(),
            ColorFormat::Nv12 | ColorFormat::P010 => !self.identity_full,
            ColorFormat::Other => {
                !self.identity_full && self.matrix_range.is_none() && self.chroma_location.is_none()
            }
        }
    }

    fn conversion(&self, format: ColorFormat) -> Option<Yuv420Conversion> {
        let format = match format {
            ColorFormat::Nv12 => Yuv420Format::Nv12,
            ColorFormat::P010 => Yuv420Format::P010,
            _ => return None,
        };
        let mut conversion = Yuv420Conversion::default_for(format);
        if let Some((matrix, range)) = self.matrix_range {
            conversion.matrix = matrix;
            conversion.range = range;
        }
        if let Some(chroma) = self.chroma_location {
            conversion.chroma_location = match chroma {
                representation::ChromaLocation::Type0 => Chroma420Location::Type0,
                representation::ChromaLocation::Type1 => Chroma420Location::Type1,
                representation::ChromaLocation::Type2 => Chroma420Location::Type2,
                representation::ChromaLocation::Type3 => Chroma420Location::Type3,
                representation::ChromaLocation::Type4 => Chroma420Location::Type4,
                representation::ChromaLocation::Type5 => Chroma420Location::Type5,
                _ => Chroma420Location::Type0,
            };
        }
        Some(conversion)
    }
}

#[derive(Debug, Default)]
pub(super) struct ColorRepresentationState {
    owner: Option<ObjectId>,
    // Submission state follows wl_surface.commit rather than renderer
    // publication, including synchronized subsurfaces. The only supported
    // representation is a no-op in the renderer's existing RGB pipeline.
    submitted: Representation,
    pending: Option<Representation>,
}

#[derive(Debug)]
struct ColorRepresentationData {
    surface: wayland_server::Weak<wl_surface::WlSurface>,
}

pub(super) fn register_global(display: &DisplayHandle) {
    display.create_global::<CompositorState, manager::WpColorRepresentationManagerV1, _>(
        protocols::versions::WP_COLOR_REPRESENTATION_MANAGER_V1,
        (),
    );
}

pub(super) fn capture_color_representation(
    data: &SurfaceData,
    attachment: Option<&PendingSurfaceAttachment>,
) -> Result<Option<Option<Yuv420Conversion>>, representation::WpColorRepresentationSurfaceV1> {
    let state = data.color_representation.get();
    // No protocol object and no attachment: no color state can change.
    if state.is_none() && attachment.is_none() {
        return Ok(None);
    }
    let old_format = data.submitted_color_format.load(Ordering::Relaxed);
    let format = match attachment {
        Some(PendingSurfaceAttachment::Buffer(buffer)) => match &buffer.data {
            PendingBufferData::Shm(_) => ColorFormat::Rgb,
            PendingBufferData::Dmabuf(buffer) => dmabuf_color_format(buffer.handle.format()),
        },
        Some(PendingSurfaceAttachment::RemoveContent) => ColorFormat::Empty,
        None => match old_format {
            0 => ColorFormat::Empty,
            1 => ColorFormat::Rgb,
            3 => ColorFormat::Nv12,
            4 => ColorFormat::P010,
            _ => ColorFormat::Other,
        },
    };
    let was_yuv = matches!(old_format, 3 | 4);
    let is_yuv = matches!(format, ColorFormat::Nv12 | ColorFormat::P010);
    let mut conversion = None;
    if let Some(state) = state {
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        // A previously validated representation with no new attachment or
        // metadata is unchanged. Avoid cloning the Wayland resource.
        if state.pending.is_none() && attachment.is_none() {
            return Ok(None);
        }
        let changed = state.pending.is_some();
        let next = state.pending.as_ref().unwrap_or(&state.submitted);
        if !next.compatible(format)
            && let Some(author) = next.author.clone()
        {
            return Err(author);
        }
        if (changed || attachment.is_some()) && (is_yuv || was_yuv) {
            conversion = Some(next.conversion(format));
        }
        if let Some(next) = state.pending.take() {
            state.submitted = next;
        }
    } else if attachment.is_some() && (is_yuv || was_yuv) {
        conversion = Some(Representation::default().conversion(format));
    }
    if attachment.is_some() && old_format != format as u8 {
        data.submitted_color_format
            .store(format as u8, Ordering::Relaxed);
    }
    Ok(conversion)
}

fn yuv_advertised(state: &CompositorState) -> bool {
    #[cfg(feature = "vulkan-yuv")]
    {
        crate::render_backend::vulkan_yuv::experimental_wayland_yuv_enabled()
            && state
                .gpu_protocol_capabilities
                .dmabuf_formats()
                .iter()
                .any(|f| {
                    crate::render_backend::vulkan_yuv::experimental_yuv_pair(f.fourcc, f.modifier)
                })
    }
    #[cfg(not(feature = "vulkan-yuv"))]
    {
        let _ = state;
        false
    }
}
fn yuv_matrix(coefficients: representation::Coefficients) -> Option<EglYuvMatrix> {
    match coefficients {
        representation::Coefficients::Bt601 => Some(EglYuvMatrix::Bt601),
        representation::Coefficients::Bt709 => Some(EglYuvMatrix::Bt709),
        representation::Coefficients::Bt2020 => Some(EglYuvMatrix::Bt2020),
        _ => None,
    }
}
impl GlobalDispatch<manager::WpColorRepresentationManagerV1, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::WpColorRepresentationManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        manager.supported_alpha_mode(representation::AlphaMode::PremultipliedElectrical);
        manager.supported_coefficients_and_ranges(
            representation::Coefficients::Identity,
            representation::Range::Full,
        );

        if yuv_advertised(state) {
            for coefficients in [
                representation::Coefficients::Bt601,
                representation::Coefficients::Bt709,
                representation::Coefficients::Bt2020,
            ] {
                for range in [representation::Range::Full, representation::Range::Limited] {
                    manager.supported_coefficients_and_ranges(coefficients, range);
                }
            }
        }
        manager.done();
    }
}

impl Dispatch<manager::WpColorRepresentationManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &manager::WpColorRepresentationManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetSurface { id, surface } = request {
            let object = init.init(
                id,
                ColorRepresentationData {
                    surface: surface.downgrade(),
                },
            );
            let Some(data) = surface.data::<SurfaceData>() else {
                return;
            };
            let mut record = data
                .color_representation
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if record.owner.is_some() {
                drop(record);
                state.post_protocol_error(
                    client,
                    resource,
                    manager::Error::SurfaceExists,
                    "surface already has a color representation object",
                );
                return;
            }
            record.owner = Some(object.id());
        }
    }
}

impl Dispatch<representation::WpColorRepresentationSurfaceV1, ColorRepresentationData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &representation::WpColorRepresentationSurfaceV1,
        request: representation::Request,
        data: &ColorRepresentationData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(surface) = data.surface.upgrade().ok().filter(Resource::is_alive) else {
            if !matches!(request, representation::Request::Destroy) {
                state.post_protocol_error(
                    client,
                    resource,
                    representation::Error::Inert,
                    "color representation surface destroyed",
                );
            }
            return;
        };
        let Some(data) = surface.data::<SurfaceData>() else {
            return;
        };
        let Some(record) = data.color_representation.get() else {
            return;
        };
        let mut record = record.lock().unwrap_or_else(|e| e.into_inner());
        if record.owner.as_ref() != Some(&resource.id()) {
            return;
        }
        if matches!(request, representation::Request::Destroy) {
            record.owner = None;
            record.pending = Some(Representation::default());
            return;
        }
        let mut pending = record
            .pending
            .clone()
            .unwrap_or_else(|| record.submitted.clone());
        let error = match request {
            representation::Request::SetAlphaMode { alpha_mode } => match alpha_mode {
                WEnum::Value(representation::AlphaMode::PremultipliedElectrical) => {
                    pending.electrical_alpha = true;
                    None
                }
                _ => Some(representation::Error::AlphaMode),
            },
            representation::Request::SetCoefficientsAndRange {
                coefficients,
                range,
            } => match (coefficients, range) {
                (
                    WEnum::Value(representation::Coefficients::Identity),
                    WEnum::Value(representation::Range::Full),
                ) => {
                    pending.identity_full = true;
                    pending.matrix_range = None;
                    None
                }
                (WEnum::Value(coeff), WEnum::Value(range))
                    if yuv_advertised(state)
                        && yuv_matrix(coeff).is_some()
                        && matches!(
                            range,
                            representation::Range::Full | representation::Range::Limited
                        ) =>
                {
                    pending.identity_full = false;
                    pending.matrix_range = Some((
                        yuv_matrix(coeff).unwrap(),
                        if range == representation::Range::Full {
                            EglYuvRange::Full
                        } else {
                            EglYuvRange::Limited
                        },
                    ));
                    None
                }
                _ => Some(representation::Error::Coefficients),
            },
            representation::Request::SetChromaLocation { chroma_location } => match chroma_location
            {
                WEnum::Value(location) => {
                    pending.chroma_location = Some(location);
                    None
                }
                _ => Some(representation::Error::ChromaLocation),
            },
            _ => return,
        };
        if let Some(error) = error {
            drop(record);
            state.post_protocol_error(
                client,
                resource,
                error,
                "unsupported color representation value",
            );
            return;
        }
        pending.author = Some(resource.clone());
        record.pending = Some(pending);
    }

    fn destroyed(
        _: &mut Self,
        _: ClientId,
        resource: &representation::WpColorRepresentationSurfaceV1,
        data: &ColorRepresentationData,
    ) {
        if let Ok(surface) = data.surface.upgrade()
            && let Some(data) = surface.data::<SurfaceData>()
            && let Some(record) = data.color_representation.get()
        {
            let mut record = record.lock().unwrap_or_else(|e| e.into_inner());
            if record.owner.as_ref() == Some(&resource.id()) {
                record.owner = None;
                record.pending = Some(Representation::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_representation_idle_and_rgb_commits_omit_conversion_deltas() {
        let data = SurfaceData::new(1);
        assert_eq!(capture_color_representation(&data, None).unwrap(), None);
        data.submitted_color_format
            .store(ColorFormat::Rgb as u8, Ordering::Relaxed);
        assert_eq!(capture_color_representation(&data, None).unwrap(), None);
        let state = data
            .color_representation
            .get_or_init(|| std::sync::Mutex::new(ColorRepresentationState::default()));
        state.lock().unwrap().pending = Some(Representation {
            identity_full: true,
            ..Default::default()
        });
        assert_eq!(capture_color_representation(&data, None).unwrap(), None);
        assert!(state.lock().unwrap().submitted.identity_full);
        assert!(state.lock().unwrap().pending.is_none());
        assert_eq!(capture_color_representation(&data, None).unwrap(), None);
        data.submitted_color_format
            .store(ColorFormat::Nv12 as u8, Ordering::Relaxed);
        assert_eq!(
            capture_color_representation(&data, Some(&PendingSurfaceAttachment::RemoveContent))
                .unwrap(),
            Some(None)
        );
    }

    #[test]
    fn color_representation_yuv_metadata_is_format_specific() {
        let r = Representation {
            matrix_range: Some((EglYuvMatrix::Bt2020, EglYuvRange::Full)),
            chroma_location: Some(representation::ChromaLocation::Type5),
            ..Default::default()
        };
        assert!(!r.compatible(ColorFormat::Rgb));
        assert!(r.compatible(ColorFormat::Nv12));
        let nv12 = r.conversion(ColorFormat::Nv12).unwrap();
        let p010 = r.conversion(ColorFormat::P010).unwrap();
        assert_eq!(nv12.matrix, EglYuvMatrix::Bt2020);
        assert_eq!(nv12.range, EglYuvRange::Full);
        assert_eq!(nv12.chroma_location, Chroma420Location::Type5);
        assert_ne!(nv12.signature(), p010.signature());
        assert!(r.conversion(ColorFormat::Empty).is_none());
    }

    #[test]
    fn color_representation_identity_requires_rgb_and_chroma_requires_yuv() {
        let identity = Representation {
            identity_full: true,
            ..Default::default()
        };
        assert!(identity.compatible(ColorFormat::Empty));
        assert!(identity.compatible(ColorFormat::Rgb));
        assert!(!identity.compatible(ColorFormat::Other));
        let chroma = Representation {
            chroma_location: Some(representation::ChromaLocation::Type0),
            ..Default::default()
        };
        assert!(chroma.compatible(ColorFormat::Empty));
        assert!(!chroma.compatible(ColorFormat::Rgb));
        assert_eq!(dmabuf_color_format(DrmFormat::Argb8888), ColorFormat::Rgb);
        assert_eq!(
            dmabuf_color_format(DrmFormat::Other(u32::from_le_bytes(*b"NV12"))),
            ColorFormat::Nv12
        );
    }
}
