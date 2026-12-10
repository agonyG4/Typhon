//! Offline comparison of the encoded DRM program with the RGB reference.
//! Does not measure physical hardware or establish renderer equivalence.
//! No alpha, filtering, blending, dithering, CRTC or connector transforms.
use super::color_pipeline::PlaneColorPipelines;
use super::color_program::ColorProgram;
use super::color_transform::{RgbTransform, Transfer};
use super::{AtomicKmsError, AtomicKmsErrorKind};

pub(super) enum ModelStage<'a> {
    Curve(Transfer, bool),
    Matrix([f64; 12]),
    Lut(&'a [u8], usize),
}
fn s31_32(value: u64) -> f64 {
    let magnitude = (value & !(1 << 63)) as f64 / 4294967296.;
    if value >> 63 != 0 {
        -magnitude
    } else {
        magnitude
    }
}
impl<'a> ModelStage<'a> {
    pub(super) fn curve(name: &str) -> Option<Self> {
        Some(match name {
            "sRGB EOTF" => Self::Curve(Transfer::Srgb, true),
            "sRGB Inverse EOTF" => Self::Curve(Transfer::Srgb, false),
            "Gamma 2.2" => Self::Curve(Transfer::Gamma22, true),
            "Gamma 2.2 Inverse" => Self::Curve(Transfer::Gamma22, false),
            _ => return None,
        })
    }
    pub(super) fn matrix(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 96 {
            return None;
        }
        Some(Self::Matrix(std::array::from_fn(|i| {
            s31_32(u64::from_ne_bytes(
                bytes[i * 8..i * 8 + 8].try_into().unwrap(),
            ))
        })))
    }
    pub(super) fn lut(bytes: &'a [u8], size: u32) -> Option<Self> {
        let n = usize::try_from(size).ok()?;
        if !(2..=16384).contains(&n)
            || n.checked_mul(16)? != bytes.len()
            || bytes.chunks_exact(16).any(|v| v[12..16] != [0; 4])
        {
            return None;
        }
        Some(Self::Lut(bytes, n))
    }
    fn separable(&self) -> bool {
        match self {
            Self::Matrix(m) => (0..3).all(|i| (0..3).all(|j| i == j || m[i * 4 + j] == 0.)),
            _ => true,
        }
    }
    fn evaluate(&self, rgb: [f64; 3]) -> [f64; 3] {
        match self {
            Self::Curve(t, true) => rgb.map(|v| t.decode(v)),
            Self::Curve(t, false) => rgb.map(|v| t.encode(v)),
            Self::Matrix(m) => std::array::from_fn(|i| {
                m[i * 4] * rgb[0] + m[i * 4 + 1] * rgb[1] + m[i * 4 + 2] * rgb[2] + m[i * 4 + 3]
            }),
            Self::Lut(bytes, n) => std::array::from_fn(|c| {
                let pos = rgb[c] * (*n - 1) as f64;
                let lo = (pos.floor() as usize).min(*n - 1);
                let hi = (lo + 1).min(*n - 1);
                let read = |i: usize| {
                    f64::from(u32::from_ne_bytes(
                        bytes[i * 16 + c * 4..i * 16 + c * 4 + 4]
                            .try_into()
                            .unwrap(),
                    )) / f64::from(u32::MAX)
                };
                let a = read(lo);
                a + (read(hi) - a) * (pos - lo as f64)
            }),
        }
    }
}

pub(super) struct ProgramModel<'a> {
    stages: smallvec::SmallVec<[ModelStage<'a>; 8]>,
}
impl<'a> ProgramModel<'a> {
    pub(super) fn new(stages: smallvec::SmallVec<[ModelStage<'a>; 8]>) -> Self {
        Self { stages }
    }
    fn separable(&self) -> bool {
        self.stages.iter().all(ModelStage::separable)
    }
    fn evaluate(&self, mut rgb: [f64; 3]) -> Result<[f64; 3], AtomicKmsError> {
        for stage in &self.stages {
            rgb = stage.evaluate(rgb);
            // Only absorb the worst-case S31.32 rounding of a unit
            // affine stage. Reject materially out-of-range intermediates,
            // because driver clipping semantics are not modeled here.
            if rgb.iter().any(|v| !(-1e-9..=1. + 1e-9).contains(v)) {
                return Err(invalid(
                    "color model intermediate outside normalized domain",
                ));
            }
            rgb = rgb.map(|v| v.clamp(0., 1.));
        }
        Ok(rgb)
    }
}
fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonCoverage {
    /// Every discrete input code per channel, independently. No blending.
    ExhaustiveSeparable,
    /// Bounded 33^3 grid, not an exhaustive or continuous error bound.
    SampledRgbCube,
    /// Caller-provided readback samples, no claim of exhaustive coverage.
    RendererReadbackSamples,
}
#[derive(Debug, Clone, Copy)]
pub struct NumericalColorComparison {
    pub coverage: ComparisonCoverage,
    pub samples: u32,
    pub max_normalized_error: f64,
    pub max_output_code_delta: u32,
    pub differing_channel_samples: u32,
}

/// Compare the actual encoded matrix/LUT payload against the reference
/// transform. Only normalized RGB at 8/10-bit input and output is modeled.
/// A sampled coupled transform never yields a proof of equivalence.
pub fn compare_rgb_program(
    reference: &RgbTransform,
    inventory: &PlaneColorPipelines,
    program: &ColorProgram,
    input_bits: u8,
    output_bits: u8,
) -> Result<NumericalColorComparison, AtomicKmsError> {
    if !matches!(input_bits, 8 | 10) || !matches!(output_bits, 8 | 10) || !reference.cube_in_range()
    {
        return Err(invalid("unsupported numerical comparison domain"));
    }
    let model = program.model(inventory)?;
    let separable = reference.is_separable() && model.separable();
    let levels = (1u32 << input_bits) - 1;
    let output = ((1u32 << output_bits) - 1) as f64;
    let mut result = NumericalColorComparison {
        coverage: if separable {
            ComparisonCoverage::ExhaustiveSeparable
        } else {
            ComparisonCoverage::SampledRgbCube
        },
        samples: 0,
        max_normalized_error: 0.,
        max_output_code_delta: 0,
        differing_channel_samples: 0,
    };
    let mut visit = |rgb: [f64; 3]| -> Result<(), AtomicKmsError> {
        let expected = reference
            .evaluate(rgb)
            .map_err(|_| invalid("reference outside color model domain"))?;
        let actual = model.evaluate(rgb)?;
        result.samples += 1;
        for (a, b) in actual.into_iter().zip(expected) {
            result.max_normalized_error = result.max_normalized_error.max((a - b).abs());
            let delta = ((a * output).round() as u32).abs_diff((b * output).round() as u32);
            result.max_output_code_delta = result.max_output_code_delta.max(delta);
            result.differing_channel_samples += u32::from(delta != 0);
        }
        Ok(())
    };
    if separable {
        for i in 0..=levels {
            visit([f64::from(i) / f64::from(levels); 3])?;
        }
    } else {
        // Sample actual discrete input codes, including endpoints.
        let code = |i: u32| f64::from((i * levels + 16) / 32) / f64::from(levels);
        for r in 0..=32 {
            for g in 0..=32 {
                for b in 0..=32 {
                    visit([code(r), code(g), code(b)])?;
                }
            }
        }
    }
    Ok(result)
}

/// Compare actual renderer readback against the encoded DRM model.
/// The caller supplies the exact normalized opaque RGB samples that
/// were sent to the shader. This is diagnostic evidence only.
pub fn compare_renderer_samples(
    inventory: &PlaneColorPipelines,
    program: &ColorProgram,
    samples: &[([f32; 3], [f32; 3])],
    output_bits: u8,
) -> Result<NumericalColorComparison, AtomicKmsError> {
    if !matches!(output_bits, 8 | 10) || samples.is_empty() || samples.len() > 65536 {
        return Err(invalid("unsupported renderer comparison domain"));
    }
    let model = program.model(inventory)?;
    let output = f64::from((1u32 << output_bits) - 1);
    let mut result = NumericalColorComparison {
        coverage: ComparisonCoverage::RendererReadbackSamples,
        samples: 0,
        max_normalized_error: 0.,
        max_output_code_delta: 0,
        differing_channel_samples: 0,
    };
    for &(input, actual) in samples {
        if input.iter().chain(&actual).any(|v| !(0. ..=1.).contains(v)) {
            return Err(invalid("renderer sample outside normalized domain"));
        }
        let expected = model.evaluate(input.map(f64::from))?;
        result.samples += 1;
        for (a, b) in actual.map(f64::from).into_iter().zip(expected) {
            result.max_normalized_error = result.max_normalized_error.max((a - b).abs());
            let delta = ((a * output).round() as u32).abs_diff((b * output).round() as u32);
            result.max_output_code_delta = result.max_output_code_delta.max(delta);
            result.differing_channel_samples += u32::from(delta != 0);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::kms::{
        PlaneId, PropertyId,
        color_pipeline::{ColorOp, ColorOpKind, ColorPipeline},
        color_program::ColorTransformOp,
        color_transform::{Gamut, RgbEncoding},
    };
    fn enc(gamut: Gamut, transfer: Transfer) -> RgbEncoding {
        RgbEncoding {
            gamut,
            transfer,
            peak_nits: 100.,
        }
    }
    fn inventory(kind: ColorOpKind) -> PlaneColorPipelines {
        PlaneColorPipelines {
            plane: PlaneId::new(65).unwrap(),
            selector: PropertyId::new(90).unwrap(),
            rejected_roots: vec![],
            pipelines: vec![ColorPipeline {
                root: 70,
                name: "model".into(),
                ops: vec![ColorOp {
                    id: 70,
                    bypass: PropertyId::new(1),
                    kind,
                }],
            }],
        }
    }
    #[test]
    fn color_equivalence_actual_hardware_inventory_model() {
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let plane = PlaneId::new(
            std::env::var("TYPHON_TEST_COLOR_PLANE")
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
        let file = PlaneColorPipelines::open_probe_file(std::path::Path::new(&path)).unwrap();
        use std::os::fd::AsFd;
        let inv = PlaneColorPipelines::discover_on_enabled_fd(file.as_fd(), plane).unwrap();
        let reference = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Srgb),
            enc(Gamut::Srgb, Transfer::Linear),
        )
        .unwrap();
        let super::super::color_transform::ColorCompilation::Candidate { program, .. } =
            reference.compile_candidate(&inv, 1e-4)
        else {
            panic!("missing hardware candidate")
        };
        for bits in [8, 10] {
            let report = compare_rgb_program(&reference, &inv, &program, bits, bits).unwrap();
            assert_eq!(report.coverage, ComparisonCoverage::ExhaustiveSeparable);
            assert!(report.max_normalized_error <= 1e-4);
            assert!(report.max_output_code_delta <= 1);
            eprintln!(
                "plane {}: {}-bit encoded-program model: {:?}; no physical color measurement",
                plane.get(),
                bits,
                report
            );
        }
    }

    #[test]
    fn color_equivalence_identity_and_wrong_encoded_matrix() {
        let inv = inventory(ColorOpKind::Matrix3x4 {
            data: PropertyId::new(2).unwrap(),
        });
        let srgb = enc(Gamut::Srgb, Transfer::Srgb);
        let reference = RgbTransform::new(srgb, srgb).unwrap();
        let bypass = ColorProgram::compile(&inv, &[]).unwrap();
        for bits in [8, 10] {
            let r = compare_rgb_program(&reference, &inv, &bypass, bits, bits).unwrap();
            assert_eq!(r.coverage, ComparisonCoverage::ExhaustiveSeparable);
            assert_eq!(r.samples, 1 << bits);
            assert_eq!(r.max_output_code_delta, 0);
        }
        let wrong = ColorProgram::compile(
            &inv,
            &[ColorTransformOp::Matrix3x4([
                0.5, 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.,
            ])],
        )
        .unwrap();
        let r = compare_rgb_program(&reference, &inv, &wrong, 10, 10).unwrap();
        assert_eq!(r.max_output_code_delta, 511);
        assert!(r.differing_channel_samples > 0);
        assert!(compare_rgb_program(&reference, &inv, &wrong, 12, 10).is_err());
    }
    #[test]
    fn color_equivalence_coupled_matrix_is_sampled_only() {
        let inv = inventory(ColorOpKind::Matrix3x4 {
            data: PropertyId::new(2).unwrap(),
        });
        let reference = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Linear),
            enc(Gamut::Bt2020, Transfer::Linear),
        )
        .unwrap();
        let m = reference.linear_matrix();
        let program = ColorProgram::compile(
            &inv,
            &[ColorTransformOp::Matrix3x4(std::array::from_fn(|i| {
                if i % 4 == 3 { 0. } else { m[i / 4][i % 4] }
            }))],
        )
        .unwrap();
        let r = compare_rgb_program(&reference, &inv, &program, 10, 10).unwrap();
        assert_eq!(r.coverage, ComparisonCoverage::SampledRgbCube);
        assert_eq!(r.samples, 33u32.pow(3));
        assert!(r.max_normalized_error < 1e-9);
        assert!(r.max_output_code_delta <= 1);
    }
    #[test]
    fn color_equivalence_actual_lut_payload_channels_and_precision() {
        let inv = inventory(ColorOpKind::Lut1d {
            data: PropertyId::new(2).unwrap(),
            size: 1024,
            interpolation: 0,
        });
        let reference = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Srgb),
            enc(Gamut::Srgb, Transfer::Linear),
        )
        .unwrap();
        let super::super::color_transform::ColorCompilation::Candidate { program, .. } =
            reference.compile_candidate(&inv, 1e-5)
        else {
            panic!("missing candidate")
        };
        let r = compare_rgb_program(&reference, &inv, &program, 10, 10).unwrap();
        assert_eq!(r.coverage, ComparisonCoverage::ExhaustiveSeparable);
        assert!(r.max_normalized_error < 1e-8);
        assert!(r.max_output_code_delta <= 1);
        let wrong = vec![[0, u32::MAX, 0]; 1024];
        let wrong = ColorProgram::compile(
            &inv,
            &[ColorTransformOp::Lut1d {
                entries: &wrong,
                interpolation: 0,
            }],
        )
        .unwrap();
        let r = compare_rgb_program(&reference, &inv, &wrong, 8, 10).unwrap();
        assert_eq!(r.max_output_code_delta, 1023);
    }
}
