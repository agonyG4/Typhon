use std::{
    collections::HashMap,
    num::{NonZeroU32, NonZeroU64},
};

use super::{AtomicKmsError, AtomicKmsErrorKind};

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(NonZeroU32);

        impl $name {
            pub const fn new(value: u32) -> Option<Self> {
                match NonZeroU32::new(value) {
                    Some(value) => Some(Self(value)),
                    None => None,
                }
            }

            pub const fn get(self) -> u32 {
                self.0.get()
            }
        }
    };
}

id_type!(ConnectorId);
id_type!(CrtcId);
id_type!(PlaneId);
id_type!(FramebufferId);
id_type!(BlobId);
id_type!(PropertyId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DrmFormatModifierPair {
    pub fourcc: u32,
    pub modifier: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageFlipToken(NonZeroU64);

impl PageFlipToken {
    pub const fn new(value: u64) -> Option<Self> {
        match NonZeroU64::new(value) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DrmObjectKind {
    Connector,
    Crtc,
    PrimaryPlane,
    CursorPlane,
    OverlayPlane,
    ColorOp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AtomicPlaneRole {
    Primary,
    Cursor,
    Overlay,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmPropertyEnum {
    pub value: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrmProperty {
    id: PropertyId,
    name: String,
    pub value: u64,
    pub values: Vec<u64>,
    pub enums: Vec<DrmPropertyEnum>,
}

impl DrmProperty {
    pub fn new(id: PropertyId, name: impl Into<String>, value: u64) -> Self {
        Self {
            id,
            name: name.into(),
            value,
            values: Vec::new(),
            enums: Vec::new(),
        }
    }

    pub fn with_metadata(
        id: PropertyId,
        name: impl Into<String>,
        value: u64,
        values: Vec<u64>,
        enums: Vec<DrmPropertyEnum>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            value,
            values,
            enums,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn id(&self) -> PropertyId {
        self.id
    }
}

#[derive(Debug, Clone)]
pub struct PropertySet {
    kind: DrmObjectKind,
    by_name: HashMap<String, DrmProperty>,
}

impl PropertySet {
    pub fn new(kind: DrmObjectKind, properties: Vec<DrmProperty>) -> Result<Self, AtomicKmsError> {
        let mut by_name = HashMap::new();
        let mut by_id = HashMap::<PropertyId, String>::new();
        for property in properties {
            if let Some(existing) = by_id.insert(property.id, property.name.clone()) {
                return Err(AtomicKmsError::new(
                    AtomicKmsErrorKind::DuplicateProperty,
                    format!(
                        "{kind:?} property id {} is shared by {existing:?} and {:?}",
                        property.id.get(),
                        property.name
                    ),
                ));
            }
            if by_name.insert(property.name.clone(), property).is_some() {
                return Err(AtomicKmsError::new(
                    AtomicKmsErrorKind::DuplicateProperty,
                    format!("{kind:?} has a duplicate property name"),
                ));
            }
        }
        Ok(Self { kind, by_name })
    }

    fn required(&self, name: &str) -> Result<PropertyId, AtomicKmsError> {
        self.by_name
            .get(name)
            .map(|property| property.id)
            .ok_or_else(|| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::MissingProperty,
                    format!("{:?} is missing required property {name}", self.kind),
                )
            })
    }

    fn optional(&self, name: &str) -> Option<PropertyId> {
        self.by_name.get(name).map(|property| property.id)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    pub fn value(&self, name: &str) -> Option<u64> {
        self.by_name.get(name).map(|property| property.value)
    }

    pub fn alpha_maximum(&self) -> Option<u64> {
        self.by_name
            .get("alpha")
            .and_then(|property| property.values.last().copied())
    }

    pub fn premultiplied_blend_value(&self) -> Option<Option<u64>> {
        let property = self.by_name.get("pixel blend mode")?;
        Some(
            property
                .enums
                .iter()
                .find(|entry| {
                    entry
                        .name
                        .chars()
                        .filter(|character| character.is_ascii_alphanumeric())
                        .collect::<String>()
                        .eq_ignore_ascii_case("premultiplied")
                })
                .map(|entry| entry.value),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectorPropertyId(pub PropertyId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CrtcPropertyId(pub PropertyId);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlanePropertyId(pub PropertyId);

#[derive(Debug, Clone)]
pub struct AtomicConnectorProperties {
    pub crtc_id: ConnectorPropertyId,
    pub vrr_capable: Option<ConnectorPropertyId>,
    pub vrr_capable_value: Option<u64>,
    pub passive_vrr_capable: Option<ConnectorPropertyId>,
    pub passive_vrr_capable_value: Option<u64>,
    pub content_type: Option<ConnectorPropertyId>,
    pub content_type_value: Option<u64>,
    pub content_type_enums: Option<Vec<DrmPropertyEnum>>,
    pub hdr_output_metadata: Option<ConnectorPropertyId>,
    pub colorspace: Option<ConnectorPropertyId>,
    pub max_bpc: Option<ConnectorPropertyId>,
}

impl AtomicConnectorProperties {
    pub fn discover(properties: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        let set = PropertySet::new(DrmObjectKind::Connector, properties.to_vec())?;
        let content_type_property = properties
            .iter()
            .find(|property| property.name().eq_ignore_ascii_case("content type"));
        let vrr_capable_property = properties
            .iter()
            .find(|property| property.name().eq_ignore_ascii_case("vrr_capable"));
        let passive = properties.iter().find(|p|p.name().eq_ignore_ascii_case("passive_vrr_capable"));
        Ok(Self {
            crtc_id: ConnectorPropertyId(set.required("CRTC_ID")?),
            vrr_capable: vrr_capable_property.map(|property| ConnectorPropertyId(property.id())),
            vrr_capable_value: vrr_capable_property.map(|property| property.value),
            passive_vrr_capable: passive.map(|p|ConnectorPropertyId(p.id())),
            passive_vrr_capable_value: passive.map(|p|p.value),
            content_type: content_type_property.map(|property| ConnectorPropertyId(property.id())),
            content_type_value: content_type_property.map(|property| property.value),
            content_type_enums: content_type_property.map(|property| property.enums.clone()),
            hdr_output_metadata: set.optional("HDR_OUTPUT_METADATA").map(ConnectorPropertyId),
            colorspace: set.optional("Colorspace").map(ConnectorPropertyId),
            max_bpc: set.optional("max bpc").map(ConnectorPropertyId),
        })
    }

    pub fn content_type_value(&self, name: &str) -> Option<u64> {
        let enums = self.content_type_enums.as_ref()?;
        enums
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .map(|entry| entry.value)
    }
}

#[derive(Debug, Clone)]
pub struct AtomicCrtcProperties {
    pub active: CrtcPropertyId,
    pub mode_id: CrtcPropertyId,
    pub out_fence_ptr: Option<CrtcPropertyId>,
    pub vrr_enabled: Option<CrtcPropertyId>,
    pub passive_vrr_disabled: Option<CrtcPropertyId>,
    pub gamma_lut: Option<CrtcPropertyId>,
    pub degamma_lut: Option<CrtcPropertyId>,
    pub ctm: Option<CrtcPropertyId>,
}

impl AtomicCrtcProperties {
    pub fn discover(properties: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        let set = PropertySet::new(DrmObjectKind::Crtc, properties.to_vec())?;
        Ok(Self {
            active: CrtcPropertyId(set.required("ACTIVE")?),
            mode_id: CrtcPropertyId(set.required("MODE_ID")?),
            out_fence_ptr: set.optional("OUT_FENCE_PTR").map(CrtcPropertyId),
            vrr_enabled: set.optional("VRR_ENABLED").map(CrtcPropertyId),
            passive_vrr_disabled: set.optional("PASSIVE_VRR_DISABLED").map(CrtcPropertyId),
            gamma_lut: set.optional("GAMMA_LUT").map(CrtcPropertyId),
            degamma_lut: set.optional("DEGAMMA_LUT").map(CrtcPropertyId),
            ctm: set.optional("CTM").map(CrtcPropertyId),
        })
    }
}

/// Exact kernel enum values, discovered by name rather than assuming that
/// a driver's numeric enum values match DRM's conventional ordering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaneColorEnums {
    matrices: [Option<u64>; 3],
    ranges: [Option<u64>; 2],
}
impl PlaneColorEnums {
    fn discover(properties: &[DrmProperty]) -> Self {
        fn lookup(properties: &[DrmProperty], prop: &str, name: &str) -> Option<u64> {
            let p = properties.iter().find(|p| p.name() == prop)?;
            p.enums
                .iter()
                .find(|v| v.name.eq_ignore_ascii_case(name))
                .map(|v| v.value)
        }
        Self {
            matrices: [
                "ITU-R BT.601 YCbCr",
                "ITU-R BT.709 YCbCr",
                "ITU-R BT.2020 YCbCr",
            ]
            .map(|n| lookup(properties, "COLOR_ENCODING", n)),
            ranges: ["YCbCr limited range", "YCbCr full range"]
                .map(|n| lookup(properties, "COLOR_RANGE", n)),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlaneYuvColorAssignment {
    pub encoding: (PlanePropertyId, u64),
    pub range: (PlanePropertyId, u64),
}
#[derive(Debug, Clone)]
pub struct AtomicPlaneProperties {
    pub fb_id: PlanePropertyId,
    pub crtc_id: PlanePropertyId,
    pub src_x: PlanePropertyId,
    pub src_y: PlanePropertyId,
    pub src_w: PlanePropertyId,
    pub src_h: PlanePropertyId,
    pub crtc_x: PlanePropertyId,
    pub crtc_y: PlanePropertyId,
    pub crtc_w: PlanePropertyId,
    pub crtc_h: PlanePropertyId,
    pub plane_type: PlanePropertyId,
    pub in_fence_fd: Option<PlanePropertyId>,
    pub in_formats: Option<PlanePropertyId>,
    pub in_formats_async: Option<PlanePropertyId>,
    pub damage_clips: Option<PlanePropertyId>,
    pub rotation: Option<PlanePropertyId>,
    /// Bit positions advertised by the rotation bitmask property.
    pub rotation_mask: u32,
    pub alpha: Option<PlanePropertyId>,
    pub pixel_blend_mode: Option<PlanePropertyId>,
    pub color_encoding: Option<PlanePropertyId>,
    pub color_range: Option<PlanePropertyId>,
    pub color_enums: PlaneColorEnums,
    /// Only visible after the client opts into the color-pipeline API.
    /// Presence alone does not prove an equivalent programmable chain.
    pub color_pipeline: Option<PlanePropertyId>,
    pub zpos: Option<PlanePropertyId>,
}

impl AtomicPlaneProperties {
    pub fn supports_rotation(&self, rotation: u32) -> bool {
        rotation == drm_sys::DRM_MODE_ROTATE_0
            || (self.rotation.is_some() && rotation != 0 && rotation & !self.rotation_mask == 0)
    }

    /// Only the matrix and range are represented by these legacy KMS
    /// properties. The caller must independently prove format/modifier,
    /// chroma siting, geometry, color pipeline, and TEST_ONLY validity.
    pub fn yuv_color_assignment(
        &self,
        conversion: crate::render_backend::yuv::Yuv420Conversion,
    ) -> Option<PlaneYuvColorAssignment> {
        use crate::render_backend::egl_gles::{EglYuvMatrix, EglYuvRange};
        if self.color_pipeline.is_some() { return None; }
        let matrix = match conversion.matrix {
            EglYuvMatrix::Bt601 => 0,
            EglYuvMatrix::Bt709 => 1,
            EglYuvMatrix::Bt2020 => 2,
        };
        let range = match conversion.range {
            EglYuvRange::Limited => 0,
            EglYuvRange::Full => 1,
        };
        Some(PlaneYuvColorAssignment {
            encoding: (self.color_encoding?, self.color_enums.matrices[matrix]?),
            range: (self.color_range?, self.color_enums.ranges[range]?),
        })
    }
    pub fn rgb_full_range_assignment(&self) -> Option<(PlanePropertyId, u64)> {
        if self.color_pipeline.is_some() { return None; }
        Some((self.color_range?, self.color_enums.ranges[1]?))
    }

    pub fn discover(properties: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        Self::discover_for_role(properties, AtomicPlaneRole::Primary)
    }

    pub fn discover_cursor(properties: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        Self::discover_for_role(properties, AtomicPlaneRole::Cursor)
    }

    pub fn discover_overlay(properties: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        Self::discover_for_role(properties, AtomicPlaneRole::Overlay)
    }

    fn discover_for_role(
        properties: &[DrmProperty],
        role: AtomicPlaneRole,
    ) -> Result<Self, AtomicKmsError> {
        let kind = match role {
            AtomicPlaneRole::Primary => DrmObjectKind::PrimaryPlane,
            AtomicPlaneRole::Cursor => DrmObjectKind::CursorPlane,
            AtomicPlaneRole::Overlay => DrmObjectKind::OverlayPlane,
        };
        let set = PropertySet::new(kind, properties.to_vec())?;
        Ok(Self {
            fb_id: PlanePropertyId(set.required("FB_ID")?),
            crtc_id: PlanePropertyId(set.required("CRTC_ID")?),
            src_x: PlanePropertyId(set.required("SRC_X")?),
            src_y: PlanePropertyId(set.required("SRC_Y")?),
            src_w: PlanePropertyId(set.required("SRC_W")?),
            src_h: PlanePropertyId(set.required("SRC_H")?),
            crtc_x: PlanePropertyId(set.required("CRTC_X")?),
            crtc_y: PlanePropertyId(set.required("CRTC_Y")?),
            crtc_w: PlanePropertyId(set.required("CRTC_W")?),
            crtc_h: PlanePropertyId(set.required("CRTC_H")?),
            plane_type: PlanePropertyId(set.required("type")?),
            in_fence_fd: set.optional("IN_FENCE_FD").map(PlanePropertyId),
            in_formats: set.optional("IN_FORMATS").map(PlanePropertyId),
            in_formats_async: set.optional("IN_FORMATS_ASYNC").map(PlanePropertyId),
            damage_clips: set.optional("FB_DAMAGE_CLIPS").map(PlanePropertyId),
            rotation: set.optional("rotation").map(PlanePropertyId),
            rotation_mask: properties.iter().find(|property| property.name() == "rotation")
                .map_or(0, |property| property.enums.iter().filter_map(|entry|
                    u32::try_from(entry.value).ok().and_then(|bit| 1u32.checked_shl(bit)))
                    .fold(0, |mask, bit| mask | bit)),
            alpha: set.optional("alpha").map(PlanePropertyId),
            pixel_blend_mode: set.optional("pixel blend mode").map(PlanePropertyId),
            color_encoding: set.optional("COLOR_ENCODING").map(PlanePropertyId),
            color_range: set.optional("COLOR_RANGE").map(PlanePropertyId),
            color_enums: PlaneColorEnums::discover(properties),
            color_pipeline: set.optional("COLOR_PIPELINE").map(PlanePropertyId),
            zpos: set.optional("zpos").map(PlanePropertyId),
        })
    }
}

#[derive(Debug, Clone)]
pub struct AtomicCursorPlaneProperties {
    pub plane_id: u32,
    pub crtc_id: u32,
    pub fb_id: u32,
    pub crtc_x: u32,
    pub crtc_y: u32,
    pub crtc_w: u32,
    pub crtc_h: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub in_formats: Option<u32>,
    pub rotation: Option<u32>,
    pub property_ids: AtomicPlaneProperties,
    pub format_modifier: DrmFormatModifierPair,
    pub alpha_maximum: Option<u64>,
    pub pixel_blend_mode_premultiplied: Option<u64>,
}

/// A hardware overlay plane usable by the target CRTC. Overlay planes carry a
/// client buffer that is scanned out above (or below, see `zpos`) the primary
/// plane without being composited by the GPU.
#[derive(Debug, Clone)]
pub struct AtomicOverlayPlaneProperties {
    pub plane_id: PlaneId,
    pub property_ids: AtomicPlaneProperties,
    /// Plain format list from the plane object; used when `IN_FORMATS` is absent.
    pub formats: Vec<u32>,
    /// Exact format/modifier pairs from `IN_FORMATS`.
    pub scanout_formats: Vec<DrmFormatModifierPair>,
    pub alpha_maximum: Option<u64>,
    pub pixel_blend_mode_premultiplied: Option<u64>,
    /// Current `zpos` value, when the plane exposes the property.
    pub zpos_value: Option<u64>,
}

impl AtomicOverlayPlaneProperties {
    /// Static filtering only: scaler limits and shared bandwidth remain
    /// subject to an exact combined atomic test.
    pub fn supports_geometry(&self, format: u32, modifier: u64, geometry: super::AtomicPlaneGeometry) -> bool {
        self.supports(format, modifier)
            && self.property_ids.supports_rotation(geometry.rotation)
            && geometry.has_integer_source()
    }

    /// Whether the plane can scan out `format` with `modifier`.
    pub fn supports(&self, format: u32, modifier: u64) -> bool {
        if self.scanout_formats.is_empty() {
            return self.formats.contains(&format);
        }
        self.scanout_formats
            .iter()
            .any(|pair| pair.fourcc == format && pair.modifier == modifier)
    }
}

pub fn parse_in_formats_blob(bytes: &[u8]) -> Result<Vec<DrmFormatModifierPair>, AtomicKmsError> {
    const HEADER_SIZE: usize = 24;
    const MODIFIER_SIZE: usize = 24;
    if bytes.len() < HEADER_SIZE {
        return Err(malformed_blob(
            "blob is smaller than drm_format_modifier_blob",
        ));
    }

    let count_formats = read_u32(bytes, 8)? as usize;
    let formats_offset = read_u32(bytes, 12)? as usize;
    let count_modifiers = read_u32(bytes, 16)? as usize;
    let modifiers_offset = read_u32(bytes, 20)? as usize;
    if formats_offset < HEADER_SIZE || modifiers_offset < HEADER_SIZE {
        return Err(malformed_blob(
            "format/modifier data overlaps the blob header",
        ));
    }
    let formats_range = checked_blob_range(bytes, formats_offset, count_formats, 4, "formats")?;
    let modifiers_range = checked_blob_range(
        bytes,
        modifiers_offset,
        count_modifiers,
        MODIFIER_SIZE,
        "modifiers",
    )?;

    let formats = formats_range
        .step_by(4)
        .map(|offset| read_u32(bytes, offset))
        .collect::<Result<Vec<_>, _>>()?;
    let mut pairs = Vec::new();
    for offset in modifiers_range.step_by(MODIFIER_SIZE) {
        let mask = read_u64(bytes, offset)?;
        let format_offset = read_u32(bytes, offset + 8)? as usize;
        let modifier = read_u64(bytes, offset + 16)?;
        for bit in 0..64usize {
            if mask & (1u64 << bit) == 0 {
                continue;
            }
            let index = format_offset
                .checked_add(bit)
                .ok_or_else(|| malformed_blob("modifier format index overflow"))?;
            let fourcc = formats.get(index).copied().ok_or_else(|| {
                malformed_blob("modifier bit selects a format outside count_formats")
            })?;
            pairs.push(DrmFormatModifierPair { fourcc, modifier });
        }
    }
    pairs.sort_unstable();
    pairs.dedup();
    Ok(pairs)
}

fn checked_blob_range(
    bytes: &[u8],
    offset: usize,
    count: usize,
    stride: usize,
    label: &str,
) -> Result<std::ops::Range<usize>, AtomicKmsError> {
    let byte_count = count
        .checked_mul(stride)
        .ok_or_else(|| malformed_blob(format!("{label} byte count overflow")))?;
    let end = offset
        .checked_add(byte_count)
        .ok_or_else(|| malformed_blob(format!("{label} end offset overflow")))?;
    if end > bytes.len() {
        return Err(malformed_blob(format!(
            "{label} range {offset}..{end} exceeds blob size {}",
            bytes.len()
        )));
    }
    Ok(offset..end)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, AtomicKmsError> {
    let value = bytes
        .get(offset..offset.saturating_add(4))
        .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
        .ok_or_else(|| malformed_blob("truncated u32 in format-modifier blob"))?;
    Ok(u32::from_ne_bytes(value))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, AtomicKmsError> {
    let value = bytes
        .get(offset..offset.saturating_add(8))
        .and_then(|slice| <[u8; 8]>::try_from(slice).ok())
        .ok_or_else(|| malformed_blob("truncated u64 in format-modifier blob"))?;
    Ok(u64::from_ne_bytes(value))
}

fn malformed_blob(detail: impl Into<String>) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::MalformedPropertyBlob, detail)
}
