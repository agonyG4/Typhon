//! Static qualification of direct cursor DMA-BUF candidates.
//! This does not transfer a client release obligation or prove KMS support.
//! The caller must establish lifetime and acquire-fence ownership before import.
use oblivion_one::compositor::RenderableSurface;
use oblivion_one::cursor_geometry::{
    CursorGeometry, CursorHotspot, CursorSize, geometry_for_surface,
};
use oblivion_one::native::kms::DrmFormatModifierPair;
use oblivion_one::render_backend::buffer::{
    DmabufBufferHandle, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};
use wayland_server::protocol::wl_output::Transform as BufferTransform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorDmabufRejection {
    NotDmabuf,
    Format,
    Layout,
    Geometry,
    Transform,
    Alpha,
    Color,
}

impl CursorDmabufRejection {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotDmabuf => "not_dmabuf",
            Self::Format => "format_modifier",
            Self::Layout => "layout",
            Self::Geometry => "geometry",
            Self::Transform => "transform_or_viewport",
            Self::Alpha => "alpha_multiplier",
            Self::Color => "color_requires_composition",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CursorDmabufCandidate {
    pub(crate) geometry: CursorGeometry,
    pub(crate) plane: DmabufPlaneDescriptor,
}

/// Initially qualify only the selected, explicit ARGB8888 LINEAR pair.
/// A tiled or implicit modifier must never be relabelled as linear.
fn qualify_layout(
    buffer: &DmabufBufferHandle,
    selected: DrmFormatModifierPair,
    extent: (u32, u32),
) -> Result<DmabufPlaneDescriptor, CursorDmabufRejection> {
    use CursorDmabufRejection::*;
    if buffer.format() != DrmFormat::Argb8888
        || selected.fourcc != DrmFormat::ARGB8888_FOURCC
        || selected.modifier != DrmModifier::LINEAR.0
    {
        return Err(Format);
    }
    let [plane] = buffer.planes() else {
        return Err(Layout);
    };
    let plane = plane.descriptor();
    if plane.modifier != DrmModifier::LINEAR {
        return Err(Format);
    }
    let size = buffer.size();
    if size.width == 0 || size.height == 0 || size.width > extent.0 || size.height > extent.1 {
        return Err(Geometry);
    }
    let row = size.width.checked_mul(4).ok_or(Layout)?;
    if plane.plane_index != 0
        || plane.stride < row
        || plane.stride % 4 != 0
        || plane.offset % 4 != 0
    {
        return Err(Layout);
    }
    // The complete last row must be representable; kernel import still has
    // to verify the real backing length.
    u64::from(plane.offset)
        .checked_add(u64::from(size.height - 1) * u64::from(plane.stride))
        .and_then(|end| end.checked_add(u64::from(row)))
        .ok_or(Layout)?;
    Ok(plane)
}

pub(crate) fn qualify_cursor_dmabuf(
    surface: &RenderableSurface,
    hotspot: (i32, i32),
    output_scale: f64,
    output_transform: u32,
    selected: DrmFormatModifierPair,
    extent: (u32, u32),
) -> Result<CursorDmabufCandidate, CursorDmabufRejection> {
    use CursorDmabufRejection::*;
    if !surface.buffer.rgb_transfer().is_identity() {
        return Err(Color);
    }
    let buffer = surface.dmabuf_handle().ok_or(NotDmabuf)?;
    if !surface.alpha_is_identity() {
        return Err(Alpha);
    }
    if output_transform != 0
        || surface.buffer_transform != BufferTransform::Normal
        || surface.viewport_source.is_some()
        || surface.viewport_destination.is_some()
    {
        return Err(Transform);
    }
    let plane = qualify_layout(buffer, selected, extent)?;
    if !output_scale.is_finite() || output_scale <= 0.0 {
        return Err(Geometry);
    }
    let size = buffer.size();
    let geometry = geometry_for_surface(
        CursorSize::new(size.width, size.height),
        surface.buffer_scale,
        surface.buffer_transform,
        None,
        CursorHotspot::new(hotspot.0, hotspot.1),
        output_scale,
    )
    .map_err(|_| Geometry)?;
    if geometry.physical_size != CursorSize::new(size.width, size.height)
        || geometry.logical_size != CursorSize::new(surface.width, surface.height)
    {
        return Err(Geometry);
    }
    Ok(CursorDmabufCandidate { geometry, plane })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::render_backend::buffer::{BufferSize, DmabufPlane};
    fn buffer(
        format: DrmFormat,
        modifier: DrmModifier,
        stride: u32,
        offset: u32,
    ) -> DmabufBufferHandle {
        DmabufBufferHandle::new(
            BufferSize::new(32, 32).unwrap(),
            format,
            vec![DmabufPlane::new(
                std::fs::File::open("/dev/null").unwrap().into(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset,
                    stride,
                    modifier,
                },
            )],
        )
        .unwrap()
    }
    const PAIR: DrmFormatModifierPair = DrmFormatModifierPair {
        fourcc: DrmFormat::ARGB8888_FOURCC,
        modifier: 0,
    };

    #[test]
    fn cursor_dmabuf_qualification_requires_exact_linear_argb() {
        assert!(
            qualify_layout(
                &buffer(DrmFormat::Argb8888, DrmModifier::LINEAR, 128, 0),
                PAIR,
                (64, 64)
            )
            .is_ok()
        );
        for format in [DrmFormat::Xrgb8888, DrmFormat::Xbgr8888] {
            assert_eq!(
                qualify_layout(&buffer(format, DrmModifier::LINEAR, 128, 0), PAIR, (64, 64)),
                Err(CursorDmabufRejection::Format)
            );
        }
        for modifier in [DrmModifier::INVALID, DrmModifier(7)] {
            assert_eq!(
                qualify_layout(
                    &buffer(DrmFormat::Argb8888, modifier, 128, 0),
                    PAIR,
                    (64, 64)
                ),
                Err(CursorDmabufRejection::Format)
            );
        }
    }

    #[test]
    fn cursor_dmabuf_qualification_checks_extent_stride_and_offset() {
        let valid = buffer(DrmFormat::Argb8888, DrmModifier::LINEAR, 128, 0);
        assert_eq!(
            qualify_layout(&valid, PAIR, (16, 64)),
            Err(CursorDmabufRejection::Geometry)
        );
        // Misaligned offsets are rejected even earlier by DmabufBufferHandle::new.
        for (stride, offset) in [(124, 0), (129, 0)] {
            assert_eq!(
                qualify_layout(
                    &buffer(DrmFormat::Argb8888, DrmModifier::LINEAR, stride, offset),
                    PAIR,
                    (64, 64)
                ),
                Err(CursorDmabufRejection::Layout)
            );
        }
    }
}
