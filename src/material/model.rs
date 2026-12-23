use serde::{Deserialize, Serialize};

pub const MATERIAL_CONFIGURATION_VERSION: u8 = 1;
pub const DEFAULT_MATERIAL_POSITION: f32 = 0.5;
pub const MATERIAL_VALUE_MIN: f32 = 0.0;
pub const MATERIAL_VALUE_MAX: f32 = 1.0;
/// Dual Kawase depth of the builtin material when no override is set.
pub const DEFAULT_MATERIAL_BLUR_PASSES: u8 = 3;
/// Zero passes means no blur at all: the material only adjusts the colors of
/// the backdrop, which is what a clear glass surface wants.
pub const MATERIAL_BLUR_PASSES_MIN: u8 = 0;
pub const MATERIAL_BLUR_PASSES_MAX: u8 = 6;
/// Brightness and contrast multipliers; one leaves the blurred colors alone.
pub const MATERIAL_LOOK_MAX: f32 = 2.0;
pub const DEFAULT_MATERIAL_BRIGHTNESS: f32 = 1.0;
pub const DEFAULT_MATERIAL_CONTRAST: f32 = 1.0;
/// Extra saturation of the blurred colors; zero adds none.
pub const DEFAULT_MATERIAL_VIBRANCY: f32 = 0.0;
/// Liquid Glass strength every rounded blur gets when it asks for none of its own.
pub const DEFAULT_MATERIAL_GLASS: f32 = 0.0;
/// Acrylic strength; zero is the plain blur.
pub const DEFAULT_MATERIAL_ACRYLIC: f32 = 0.0;
/// Grey the acrylic settles on, the dark theme's; a light theme wants about 0.95.
pub const DEFAULT_MATERIAL_ACRYLIC_TONE: f32 = 0.17;
/// What the acrylic blurs with unless overridden: about 30 px of sigma, a
/// quarter more saturation and a visible grain, whatever the position is.
const ACRYLIC_BLUR: f32 = 0.825;
const ACRYLIC_BLUR_PASSES: u8 = 4;
const ACRYLIC_VIBRANCY: f32 = 0.25;
const ACRYLIC_NOISE: f32 = 0.5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialConfiguration {
    pub version: u8,
    pub position: f32,
    pub overrides: MaterialOverrides,
}

impl Default for MaterialConfiguration {
    fn default() -> Self {
        Self {
            version: MATERIAL_CONFIGURATION_VERSION,
            position: DEFAULT_MATERIAL_POSITION,
            overrides: MaterialOverrides::default(),
        }
    }
}

impl MaterialConfiguration {
    pub fn validate(&self) -> Result<(), MaterialConfigurationError> {
        if self.version != MATERIAL_CONFIGURATION_VERSION {
            return Err(MaterialConfigurationError::UnsupportedVersion(self.version));
        }
        validate_normalized(self.position, MaterialDimension::Position)?;
        self.overrides.validate()
    }

    pub fn effective(&self) -> Result<EffectiveMaterial, MaterialConfigurationError> {
        self.validate()?;
        MaterialCurveV1::resolve(self.position, &self.overrides)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialOverrides {
    pub blur: Option<f32>,
    pub saturation: Option<f32>,
    pub noise: Option<f32>,
    /// Maximum Dual Kawase depth. Each level doubles the reachable blur size
    /// and the blur slider spans what this depth can reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur_passes: Option<u8>,
    /// Multiplier on the blurred colors, `0.0..=2.0`; one is neutral.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f32>,
    /// Contrast of the blurred colors around mid grey, `0.0..=2.0`; one is
    /// neutral and lower flattens them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contrast: Option<f32>,
    /// Saturation added on top of the material's own, `0.0..=1.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vibrancy: Option<f32>,
    /// Liquid Glass strength, `0.0..=1.0`, that every blur with a rounded
    /// shape gets unless it asks for a glass of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass: Option<f32>,
    /// Acrylic strength, `0.0..=1.0`: a wide blur whose lightness is pulled to
    /// `acrylic_tone`, with a tint and grain. Zero is the plain blur.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acrylic: Option<f32>,
    /// Grey level the acrylic settles on, `0.0..=1.0` from black to white.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acrylic_tone: Option<f32>,
}

impl MaterialOverrides {
    pub fn validate(&self) -> Result<(), MaterialConfigurationError> {
        for (dimension, value) in [
            (MaterialDimension::Blur, self.blur),
            (MaterialDimension::Saturation, self.saturation),
            (MaterialDimension::Noise, self.noise),
        ] {
            if let Some(value) = value {
                validate_normalized(value, dimension)?;
            }
        }
        if let Some(passes) = self.blur_passes
            && !(MATERIAL_BLUR_PASSES_MIN..=MATERIAL_BLUR_PASSES_MAX).contains(&passes)
        {
            return Err(MaterialConfigurationError::OutOfRange(
                MaterialDimension::BlurPasses,
            ));
        }
        for (dimension, value, max) in [
            (
                MaterialDimension::Brightness,
                self.brightness,
                MATERIAL_LOOK_MAX,
            ),
            (
                MaterialDimension::Contrast,
                self.contrast,
                MATERIAL_LOOK_MAX,
            ),
            (
                MaterialDimension::Vibrancy,
                self.vibrancy,
                MATERIAL_VALUE_MAX,
            ),
            (MaterialDimension::Glass, self.glass, MATERIAL_VALUE_MAX),
            (MaterialDimension::Acrylic, self.acrylic, MATERIAL_VALUE_MAX),
            (
                MaterialDimension::AcrylicTone,
                self.acrylic_tone,
                MATERIAL_VALUE_MAX,
            ),
        ] {
            if let Some(value) = value {
                if !value.is_finite() {
                    return Err(MaterialConfigurationError::NonFinite(dimension));
                }
                if !(MATERIAL_VALUE_MIN..=max).contains(&value) {
                    return Err(MaterialConfigurationError::OutOfRange(dimension));
                }
            }
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        self.blur = None;
        self.saturation = None;
        self.noise = None;
        self.blur_passes = None;
        self.brightness = None;
        self.contrast = None;
        self.vibrancy = None;
        self.glass = None;
        self.acrylic = None;
        self.acrylic_tone = None;
    }

    pub fn is_empty(&self) -> bool {
        self.blur.is_none()
            && self.saturation.is_none()
            && self.noise.is_none()
            && self.blur_passes.is_none()
            && self.brightness.is_none()
            && self.contrast.is_none()
            && self.vibrancy.is_none()
            && self.glass.is_none()
            && self.acrylic.is_none()
            && self.acrylic_tone.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectiveMaterial {
    /// Normalized blur strength. Typhon maps this to compositor-owned blur tuning.
    pub blur: f32,
    /// Normalized saturation intent. One is the strongest point on this semantic curve.
    pub saturation: f32,
    /// Normalized noise amount.
    pub noise: f32,
    /// Maximum Dual Kawase depth the blur may use.
    #[serde(default = "default_material_blur_passes")]
    pub blur_passes: u8,
    /// Multiplier on the blurred colors, `0.0..=2.0`.
    #[serde(default = "default_material_brightness")]
    pub brightness: f32,
    /// Contrast around mid grey, `0.0..=2.0`.
    #[serde(default = "default_material_contrast")]
    pub contrast: f32,
    /// Saturation added on top of `saturation`, `0.0..=1.0`.
    #[serde(default = "default_material_vibrancy")]
    pub vibrancy: f32,
    /// Liquid Glass strength of blurs that ask for none, `0.0..=1.0`.
    #[serde(default = "default_material_glass")]
    pub glass: f32,
    /// Acrylic strength, `0.0..=1.0`; zero is the plain blur.
    #[serde(default = "default_material_acrylic")]
    pub acrylic: f32,
    /// Grey level the acrylic settles on, `0.0..=1.0`.
    #[serde(default = "default_material_acrylic_tone")]
    pub acrylic_tone: f32,
}

const fn default_material_acrylic() -> f32 {
    DEFAULT_MATERIAL_ACRYLIC
}

const fn default_material_acrylic_tone() -> f32 {
    DEFAULT_MATERIAL_ACRYLIC_TONE
}

const fn default_material_glass() -> f32 {
    DEFAULT_MATERIAL_GLASS
}

const fn default_material_brightness() -> f32 {
    DEFAULT_MATERIAL_BRIGHTNESS
}

const fn default_material_contrast() -> f32 {
    DEFAULT_MATERIAL_CONTRAST
}

const fn default_material_vibrancy() -> f32 {
    DEFAULT_MATERIAL_VIBRANCY
}

const fn default_material_blur_passes() -> u8 {
    DEFAULT_MATERIAL_BLUR_PASSES
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialConfigSource {
    Default,
    Persisted,
    Runtime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialCapabilities {
    pub blur_override: bool,
    pub saturation_override: bool,
    pub noise_override: bool,
}

impl MaterialCapabilities {
    pub const fn unavailable() -> Self {
        Self {
            blur_override: false,
            saturation_override: false,
            noise_override: false,
        }
    }

    pub const fn full() -> Self {
        Self {
            blur_override: true,
            saturation_override: true,
            noise_override: true,
        }
    }
}

impl Default for MaterialCapabilities {
    fn default() -> Self {
        Self::unavailable()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialSnapshot {
    pub generation: u64,
    pub source: MaterialConfigSource,
    pub configuration: MaterialConfiguration,
    pub effective: EffectiveMaterial,
    pub capabilities: MaterialCapabilities,
}

impl MaterialSnapshot {
    pub fn new(
        generation: u64,
        source: MaterialConfigSource,
        configuration: MaterialConfiguration,
        capabilities: MaterialCapabilities,
    ) -> Result<Self, MaterialConfigurationError> {
        let effective = configuration.effective()?;
        Ok(Self {
            generation,
            source,
            configuration,
            effective,
            capabilities,
        })
    }
}

/// The one semantic Glass ↔ Frosted mapping used by Typhon.
pub struct MaterialCurveV1;

impl MaterialCurveV1 {
    pub fn resolve(
        position: f32,
        overrides: &MaterialOverrides,
    ) -> Result<EffectiveMaterial, MaterialConfigurationError> {
        validate_normalized(position, MaterialDimension::Position)?;
        overrides.validate()?;

        let position = position.clamp(MATERIAL_VALUE_MIN, MATERIAL_VALUE_MAX);
        let mut base = EffectiveMaterial {
            blur: 0.12 + 0.88 * position,
            saturation: 1.0 - 0.28 * position,
            noise: 0.02 + 0.12 * position,
            blur_passes: DEFAULT_MATERIAL_BLUR_PASSES,
            brightness: DEFAULT_MATERIAL_BRIGHTNESS,
            contrast: DEFAULT_MATERIAL_CONTRAST,
            vibrancy: DEFAULT_MATERIAL_VIBRANCY,
            glass: DEFAULT_MATERIAL_GLASS,
            acrylic: DEFAULT_MATERIAL_ACRYLIC,
            acrylic_tone: DEFAULT_MATERIAL_ACRYLIC_TONE,
        };
        let acrylic = overrides.acrylic.unwrap_or(base.acrylic);
        if acrylic > 0.0 {
            base.blur = ACRYLIC_BLUR;
            base.blur_passes = ACRYLIC_BLUR_PASSES;
            base.saturation = 1.0;
            base.vibrancy = ACRYLIC_VIBRANCY;
            base.noise = ACRYLIC_NOISE;
        }
        let effective = EffectiveMaterial {
            blur: overrides.blur.unwrap_or(base.blur),
            saturation: overrides.saturation.unwrap_or(base.saturation),
            noise: overrides.noise.unwrap_or(base.noise),
            blur_passes: overrides.blur_passes.unwrap_or(base.blur_passes),
            brightness: overrides.brightness.unwrap_or(base.brightness),
            contrast: overrides.contrast.unwrap_or(base.contrast),
            vibrancy: overrides.vibrancy.unwrap_or(base.vibrancy),
            glass: overrides.glass.unwrap_or(base.glass),
            acrylic,
            acrylic_tone: overrides.acrylic_tone.unwrap_or(base.acrylic_tone),
        };
        debug_assert!(
            [effective.blur, effective.saturation, effective.noise]
                .into_iter()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(&value))
        );
        Ok(effective)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaterialDimension {
    Position,
    Blur,
    Saturation,
    Noise,
    BlurPasses,
    Brightness,
    Contrast,
    Vibrancy,
    Glass,
    Acrylic,
    AcrylicTone,
}

impl MaterialDimension {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Position => "position",
            Self::Blur => "blur override",
            Self::Saturation => "saturation override",
            Self::Noise => "noise override",
            Self::BlurPasses => "blur passes override",
            Self::Brightness => "brightness override",
            Self::Contrast => "contrast override",
            Self::Vibrancy => "vibrancy override",
            Self::Glass => "glass override",
            Self::Acrylic => "acrylic override",
            Self::AcrylicTone => "acrylic tone override",
        }
    }
}

fn validate_normalized(
    value: f32,
    dimension: MaterialDimension,
) -> Result<(), MaterialConfigurationError> {
    if !value.is_finite() {
        return Err(MaterialConfigurationError::NonFinite(dimension));
    }
    if !(MATERIAL_VALUE_MIN..=MATERIAL_VALUE_MAX).contains(&value) {
        return Err(MaterialConfigurationError::OutOfRange(dimension));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaterialConfigurationError {
    UnsupportedVersion(u8),
    NonFinite(MaterialDimension),
    OutOfRange(MaterialDimension),
}

impl std::fmt::Display for MaterialConfigurationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(
                    formatter,
                    "unsupported material configuration version {version}"
                )
            }
            Self::NonFinite(dimension) => {
                write!(formatter, "{} must be finite", dimension.as_str())
            }
            Self::OutOfRange(MaterialDimension::BlurPasses) => write!(
                formatter,
                "blur passes override must be within {MATERIAL_BLUR_PASSES_MIN}..={MATERIAL_BLUR_PASSES_MAX}"
            ),
            Self::OutOfRange(
                dimension @ (MaterialDimension::Brightness | MaterialDimension::Contrast),
            ) => {
                write!(formatter, "{} must be within 0.0..=2.0", dimension.as_str())
            }
            Self::OutOfRange(dimension) => {
                write!(formatter, "{} must be within 0.0..=1.0", dimension.as_str())
            }
        }
    }
}

impl std::error::Error for MaterialConfigurationError {}
