//! Canonical Astrea display-profile v1 wire contract. Keep the vendored Login copy byte-identical.
use serde::{Deserialize, Serialize};

pub(crate) const MAX_OUTPUT_CONFIGURATION_BYTES: usize = 4096;
const MAX_OUTPUT_CONNECTOR_NAME_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersistedOutputPhysicalSize {
    pub(crate) width_mm: u32,
    pub(crate) height_mm: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct NativeOutputModeTimingFingerprint {
    pub(crate) clock: u32,
    pub(crate) hdisplay: u16,
    pub(crate) hsync_start: u16,
    pub(crate) hsync_end: u16,
    pub(crate) htotal: u16,
    pub(crate) hskew: u16,
    pub(crate) vdisplay: u16,
    pub(crate) vsync_start: u16,
    pub(crate) vsync_end: u16,
    pub(crate) vtotal: u16,
    pub(crate) vscan: u16,
    pub(crate) flags: u32,
}

impl NativeOutputModeTimingFingerprint {
    fn is_valid(self) -> bool {
        self.clock > 0
            && self.hdisplay > 0
            && self.hsync_start >= self.hdisplay
            && self.hsync_end >= self.hsync_start
            && self.htotal >= self.hsync_end
            && self.vdisplay > 0
            && self.vsync_start >= self.vdisplay
            && self.vsync_end >= self.vsync_start
            && self.vtotal >= self.vsync_end
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PersistedOutputConfiguration {
    pub(crate) version: u32,
    pub(crate) connector_name: String,
    pub(crate) physical_size_mm: Option<PersistedOutputPhysicalSize>,
    pub(crate) mode: NativeOutputModeTimingFingerprint,
    /// Absent in files written before color depth was configurable; those
    /// keep the 8-bit default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) color_depth_bits: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistedOutputConfigurationError {
    TooLarge,
    Invalid,
}

impl PersistedOutputConfiguration {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, PersistedOutputConfigurationError> {
        if bytes.len() > MAX_OUTPUT_CONFIGURATION_BYTES {
            return Err(PersistedOutputConfigurationError::TooLarge);
        }
        let configuration: Self = serde_json::from_slice(bytes)
            .map_err(|_| PersistedOutputConfigurationError::Invalid)?;
        configuration.validate()?;
        Ok(configuration)
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, PersistedOutputConfigurationError> {
        self.validate()?;
        let bytes =
            serde_json::to_vec(self).map_err(|_| PersistedOutputConfigurationError::Invalid)?;
        if bytes.len() > MAX_OUTPUT_CONFIGURATION_BYTES {
            return Err(PersistedOutputConfigurationError::TooLarge);
        }
        Ok(bytes)
    }

    pub(crate) fn validate(&self) -> Result<(), PersistedOutputConfigurationError> {
        let connector_name = self.connector_name.as_bytes();
        let connector_identity_is_valid = !connector_name.is_empty()
            && connector_name.len() <= MAX_OUTPUT_CONNECTOR_NAME_BYTES
            && self.connector_name != "Display"
            && connector_name.iter().all(u8::is_ascii_graphic);
        let physical_size_is_valid = self.physical_size_mm.is_none_or(|size| {
            size.width_mm > 0
                && size.height_mm > 0
                && size.width_mm <= 100_000
                && size.height_mm <= 100_000
        });
        if self.version != 1
            || !connector_identity_is_valid
            || !physical_size_is_valid
            || !self.mode.is_valid()
            || self
                .color_depth_bits
                .is_some_and(|bits| !matches!(bits, 8 | 10))
        {
            return Err(PersistedOutputConfigurationError::Invalid);
        }
        Ok(())
    }
}
