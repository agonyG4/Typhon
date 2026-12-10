//! Reference math and offline candidate compilation for normalized RGB.
//! This module does not advertise color spaces or authorize a hardware commit.
//! No implicit tone mapping, clipping, chromatic adaptation or alpha blending.
use super::color_pipeline::{ColorOpKind, PlaneColorPipelines};
use super::color_program::{ColorProgram, ColorTransformOp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gamut {
    Srgb,
    DisplayP3,
    Bt2020,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Linear,
    Srgb,
    Gamma22,
    Pq,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RgbEncoding {
    pub gamut: Gamut,
    pub transfer: Transfer,
    /// Luminance of normalized linear white, not diffuse/reference white.
    /// PQ has an absolute 10,000 nit normalization.
    pub peak_nits: f64,
}

type Matrix = [[f64; 3]; 3];
const IDENTITY: Matrix = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
const EPS: f64 = 1e-12;
const MAX_LUT_SIZE: u32 = 16384;
const MAX_LUT_SIZES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorFallback {
    InvalidEncoding,
    NeedsGamutOrToneMapping,
    NoCompatiblePipeline,
}

#[derive(Debug)]
pub enum ColorCompilation {
    Candidate {
        program: ColorProgram,
        /// Largest sampled interpolation error of any generated 1D stage.
        /// Not an analytical error bound or end-to-end display accuracy.
        sampled_stage_error: f64,
    },
    Renderer(ColorFallback),
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn apply(m: Matrix, v: [f64; 3]) -> [f64; 3] {
    m.map(|row| dot(row, v))
}
fn mul(a: Matrix, b: Matrix) -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| dot(a[i], [b[0][j], b[1][j], b[2][j]])))
}
fn inverse(m: Matrix) -> Matrix {
    // All matrices here are derived from three fixed nondegenerate gamuts.
    let [[a, b, c], [d, e, f], [g, h, i]] = m;
    let adj = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    let det = dot([a, b, c], [adj[0][0], adj[1][0], adj[2][0]]);
    adj.map(|row| row.map(|v| v / det))
}
fn xyz(x: f64, y: f64) -> [f64; 3] {
    [x / y, 1., (1. - x - y) / y]
}
fn rgb_to_xyz(gamut: Gamut) -> Matrix {
    let primaries = match gamut {
        Gamut::Srgb => [(0.64, 0.33), (0.30, 0.60), (0.15, 0.06)],
        Gamut::DisplayP3 => [(0.68, 0.32), (0.265, 0.69), (0.15, 0.06)],
        Gamut::Bt2020 => [(0.708, 0.292), (0.170, 0.797), (0.131, 0.046)],
    };
    let columns = primaries.map(|(x, y)| xyz(x, y));
    let m = std::array::from_fn(|i| std::array::from_fn(|j| columns[j][i]));
    let gains = apply(inverse(m), xyz(0.3127, 0.3290));
    std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] * gains[j]))
}
impl Transfer {
    pub(super) fn decode(self, v: f64) -> f64 {
        match self {
            Self::Linear => v,
            Self::Srgb => {
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
            Self::Gamma22 => v.powf(2.2),
            Self::Pq => {
                let p = v.powf(32. / 2523.);
                ((p - 3424. / 4096.).max(0.) / (2413. / 128. - (2392. / 128.) * p))
                    .powf(16384. / 2610.)
            }
        }
    }
    pub(super) fn encode(self, v: f64) -> f64 {
        match self {
            Self::Linear => v,
            Self::Srgb => {
                if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1. / 2.4) - 0.055
                }
            }
            Self::Gamma22 => v.powf(1. / 2.2),
            Self::Pq => {
                let p = v.powf(2610. / 16384.);
                ((3424. / 4096. + (2413. / 128.) * p) / (1. + (2392. / 128.) * p)).powf(2523. / 32.)
            }
        }
    }
    fn named(self, decode: bool) -> Option<&'static str> {
        match (self, decode) {
            (Self::Srgb, true) => Some("sRGB EOTF"),
            (Self::Srgb, false) => Some("sRGB Inverse EOTF"),
            (Self::Gamma22, true) => Some("Gamma 2.2"),
            (Self::Gamma22, false) => Some("Gamma 2.2 Inverse"),
            // DRM's named PQ curve has a 125x domain, NOT normalized PQ.
            // Use normalized sampled curves only; never silently substitute.
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RgbTransform {
    source: RgbEncoding,
    destination: RgbEncoding,
    linear: Matrix,
}
impl RgbTransform {
    pub fn new(source: RgbEncoding, destination: RgbEncoding) -> Result<Self, ColorFallback> {
        for encoding in [source, destination] {
            if !encoding.peak_nits.is_finite()
                || encoding.peak_nits <= 0.
                || encoding.peak_nits > 10000.
                || (encoding.transfer == Transfer::Pq && encoding.peak_nits != 10000.)
            {
                return Err(ColorFallback::InvalidEncoding);
            }
        }
        let gain = source.peak_nits / destination.peak_nits;
        let gamut = if source.gamut == destination.gamut {
            IDENTITY
        } else {
            mul(
                inverse(rgb_to_xyz(destination.gamut)),
                rgb_to_xyz(source.gamut),
            )
        };
        let linear = gamut.map(|row| row.map(|v| v * gain));
        if linear.iter().flatten().any(|v| !v.is_finite()) {
            return Err(ColorFallback::InvalidEncoding);
        }
        Ok(Self {
            source,
            destination,
            linear,
        })
    }
    pub fn source_encoding(&self) -> RgbEncoding {
        self.source
    }
    pub fn destination_encoding(&self) -> RgbEncoding {
        self.destination
    }

    pub fn linear_matrix(&self) -> [[f64; 3]; 3] {
        self.linear
    }
    pub(super) fn is_separable(&self) -> bool {
        self.linear
            .iter()
            .enumerate()
            .all(|(i, row)| row.iter().enumerate().all(|(j, v)| i == j || *v == 0.))
    }

    pub fn is_identity(&self) -> bool {
        self.source == self.destination
    }
    /// Affine extrema occur at cube corners. Refuse any transform which
    /// needs mapping for a possible pixel in the normalized input cube.
    pub fn cube_in_range(&self) -> bool {
        self.linear.iter().all(|row| {
            let min = row.iter().map(|v| v.min(0.)).sum::<f64>();
            let max = row.iter().map(|v| v.max(0.)).sum::<f64>();
            min >= -EPS && max <= 1. + EPS
        })
    }
    pub fn evaluate(&self, rgb: [f64; 3]) -> Result<[f64; 3], ColorFallback> {
        if rgb.iter().any(|v| !(0. ..=1.).contains(v)) {
            return Err(ColorFallback::InvalidEncoding);
        }
        if self.is_identity() {
            return Ok(rgb);
        }
        let linear = apply(self.linear, rgb.map(|v| self.source.transfer.decode(v)));
        if linear.iter().any(|v| !(-EPS..=1. + EPS).contains(v)) {
            return Err(ColorFallback::NeedsGamutOrToneMapping);
        }
        // Only absorb floating-point noise at the mathematical endpoints.
        Ok(linear.map(|v| self.destination.transfer.encode(v.clamp(0., 1.))))
    }
    fn affine(&self) -> [f64; 12] {
        std::array::from_fn(|i| {
            if i % 4 == 3 {
                0.
            } else {
                self.linear[i / 4][i % 4]
            }
        })
    }
    /// Offline planning: prefer identity, exact named curves + a fused
    /// linear matrix, then one combined LUT for separable conversions, then
    /// a sampled decode/matrix/encode chain. All are *unqualified* candidates.
    /// The caller chooses a maximum sampled per-stage error.
    pub fn compile_candidate(
        &self,
        inventory: &PlaneColorPipelines,
        max_error: f64,
    ) -> ColorCompilation {
        if !max_error.is_finite() || max_error < 0. || max_error > 1. {
            return ColorCompilation::Renderer(ColorFallback::InvalidEncoding);
        }
        if !self.cube_in_range() {
            return ColorCompilation::Renderer(ColorFallback::NeedsGamutOrToneMapping);
        }
        let candidate = |ops: &[ColorTransformOp<'_>], error| {
            ColorProgram::compile(inventory, ops)
                .ok()
                .map(|program| ColorCompilation::Candidate {
                    program,
                    sampled_stage_error: error,
                })
        };
        if self.is_identity() {
            return candidate(&[], 0.).unwrap_or(ColorCompilation::Renderer(
                ColorFallback::NoCompatiblePipeline,
            ));
        }
        let decode = self.source.transfer;
        let encode = self.destination.transfer;
        let matrix = self.linear != IDENTITY;
        let mut named = Vec::with_capacity(3);
        let mut available = true;
        if decode != Transfer::Linear {
            if let Some(name) = decode.named(true) {
                named.push(ColorTransformOp::Curve(name));
            } else {
                available = false;
            }
        }
        if matrix {
            named.push(ColorTransformOp::Matrix3x4(self.affine()));
        }
        if encode != Transfer::Linear {
            if let Some(name) = encode.named(false) {
                named.push(ColorTransformOp::Curve(name));
            } else {
                available = false;
            }
        }
        if available && let Some(plan) = candidate(&named, 0.) {
            return plan;
        }
        let mut sizes = smallvec::SmallVec::<[u32; MAX_LUT_SIZES]>::new();
        for op in inventory.pipelines.iter().flat_map(|chain| &chain.ops) {
            if let ColorOpKind::Lut1d {
                size,
                interpolation: 0,
                ..
            } = op.kind
                && (2..=MAX_LUT_SIZE).contains(&size)
                && !sizes.contains(&size)
            {
                if sizes.len() == MAX_LUT_SIZES {
                    return ColorCompilation::Renderer(ColorFallback::NoCompatiblePipeline);
                }
                sizes.push(size);
            }
        }
        sizes.sort_unstable();
        if self.source.gamut == self.destination.gamut {
            let gain = self.linear[0][0];
            for &size in &sizes {
                if let Some(lut) =
                    sample(size, max_error, |v| encode.encode(decode.decode(v) * gain))
                    && let Some(plan) = candidate(&[lut.op()], lut.error)
                {
                    return plan;
                }
            }
        }
        // Cache samples for this compilation only; do not regenerate a LUT
        // for every possible ordered pairing. Prefer named curves first.
        let choices = |transfer: Transfer, decoding: bool| {
            let mut variants = Vec::new();
            if transfer == Transfer::Linear {
                variants.push(Stage::None);
            } else {
                if let Some(name) = transfer.named(decoding) {
                    variants.push(Stage::Named(name));
                }
                for &size in &sizes {
                    if let Some(lut) = sample(size, max_error, |v| {
                        if decoding {
                            transfer.decode(v)
                        } else {
                            transfer.encode(v)
                        }
                    }) {
                        variants.push(Stage::Lut(lut));
                    }
                }
            }
            variants
        };
        let left = choices(decode, true);
        let right = choices(encode, false);
        for a in &left {
            for b in &right {
                let mut ops = smallvec::SmallVec::<[ColorTransformOp<'_>; 3]>::new();
                if let Some(op) = a.op() {
                    ops.push(op);
                }
                if matrix {
                    ops.push(ColorTransformOp::Matrix3x4(self.affine()));
                }
                if let Some(op) = b.op() {
                    ops.push(op);
                }
                if let Some(plan) = candidate(&ops, a.error().max(b.error())) {
                    return plan;
                }
            }
        }
        ColorCompilation::Renderer(ColorFallback::NoCompatiblePipeline)
    }
}

struct SampledLut {
    entries: Vec<[u32; 3]>,
    error: f64,
}
impl SampledLut {
    fn op(&self) -> ColorTransformOp<'_> {
        ColorTransformOp::Lut1d {
            entries: &self.entries,
            interpolation: 0,
        }
    }
}
enum Stage {
    None,
    Named(&'static str),
    Lut(SampledLut),
}
impl Stage {
    fn op(&self) -> Option<ColorTransformOp<'_>> {
        match self {
            Self::None => None,
            Self::Named(name) => Some(ColorTransformOp::Curve(name)),
            Self::Lut(lut) => Some(lut.op()),
        }
    }
    fn error(&self) -> f64 {
        match self {
            Self::Lut(lut) => lut.error,
            _ => 0.,
        }
    }
}
fn sample(size: u32, max_error: f64, f: impl Fn(f64) -> f64) -> Option<SampledLut> {
    if !(2..=MAX_LUT_SIZE).contains(&size) {
        return None;
    }
    let scale = f64::from(size - 1);
    let quant = f64::from(u32::MAX);
    let mut entries = Vec::with_capacity(size as usize);
    for i in 0..size {
        let value = f(f64::from(i) / scale);
        if !(-EPS..=1. + EPS).contains(&value) {
            return None;
        }
        entries.push([(value.clamp(0., 1.) * quant).round() as u32; 3]);
    }
    let mut error = 0f64;
    // Include knots and sample on a sixteen-subdivision grid per segment.
    // This is a reproducible measured error, not a continuous supremum.
    for (i, pair) in entries.windows(2).enumerate() {
        let a = f64::from(pair[0][0]) / quant;
        let b = f64::from(pair[1][0]) / quant;
        for j in 0..=16 {
            let t = f64::from(j) / 16.;
            let reference = f((i as f64 + t) / scale);
            if !reference.is_finite() {
                return None;
            }
            error = error.max((reference - (a + (b - a) * t)).abs());
            if error > max_error {
                return None;
            }
        }
    }
    Some(SampledLut { entries, error })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::kms::color_pipeline::{ColorOp, ColorPipeline};
    use crate::native::kms::{DrmPropertyEnum, PlaneId, PropertyId};
    fn enc(gamut: Gamut, transfer: Transfer, peak_nits: f64) -> RgbEncoding {
        RgbEncoding {
            gamut,
            transfer,
            peak_nits,
        }
    }
    fn inventory(kinds: Vec<ColorOpKind>) -> PlaneColorPipelines {
        PlaneColorPipelines {
            plane: PlaneId::new(65).unwrap(),
            selector: PropertyId::new(90).unwrap(),
            rejected_roots: vec![],
            pipelines: vec![ColorPipeline {
                root: 70,
                name: "test".into(),
                ops: kinds
                    .into_iter()
                    .enumerate()
                    .map(|(i, kind)| ColorOp {
                        id: 70 + i as u32,
                        bypass: PropertyId::new(1),
                        kind,
                    })
                    .collect(),
            }],
        }
    }
    fn lut(size: u32) -> ColorOpKind {
        ColorOpKind::Lut1d {
            data: PropertyId::new(2).unwrap(),
            size,
            interpolation: 0,
        }
    }
    fn matrix() -> ColorOpKind {
        ColorOpKind::Matrix3x4 {
            data: PropertyId::new(2).unwrap(),
        }
    }
    fn curve(name: &str) -> ColorOpKind {
        ColorOpKind::Curve {
            property: PropertyId::new(2).unwrap(),
            choices: vec![DrmPropertyEnum {
                value: 42,
                name: name.into(),
            }],
        }
    }
    fn approx(a: f64, b: f64, tolerance: f64) {
        assert!((a - b).abs() <= tolerance, "{a} != {b}");
    }
    #[test]
    fn color_transform_gamut_and_luminance_match_reference_values() {
        let srgb = enc(Gamut::Srgb, Transfer::Linear, 100.);
        let bt = enc(Gamut::Bt2020, Transfer::Linear, 100.);
        let t = RgbTransform::new(srgb, bt).unwrap();
        let expected = [
            [0.6274038959, 0.3292830384, 0.0433130657],
            [0.0690972894, 0.9195403951, 0.0113623156],
            [0.0163914389, 0.0880133079, 0.8955952532],
        ];
        for (a, b) in t
            .linear_matrix()
            .into_iter()
            .flatten()
            .zip(expected.into_iter().flatten())
        {
            approx(a, b, 1e-8);
        }
        assert!(t.cube_in_range());
        for v in t.evaluate([1.; 3]).unwrap() {
            approx(v, 1., 1e-12);
        }
        let inverse = RgbTransform::new(bt, srgb).unwrap();
        assert!(!inverse.cube_in_range());
        assert_eq!(
            inverse.evaluate([1., 0., 0.]),
            Err(ColorFallback::NeedsGamutOrToneMapping)
        );
        let dim = RgbTransform::new(srgb, enc(Gamut::DisplayP3, Transfer::Linear, 200.)).unwrap();
        for v in dim.evaluate([1.; 3]).unwrap() {
            approx(v, 0.5, 1e-12);
        }
        for source in [Gamut::Srgb, Gamut::DisplayP3, Gamut::Bt2020] {
            for destination in [Gamut::Srgb, Gamut::DisplayP3, Gamut::Bt2020] {
                let a = RgbTransform::new(
                    enc(source, Transfer::Linear, 100.),
                    enc(destination, Transfer::Linear, 100.),
                )
                .unwrap();
                let b = RgbTransform::new(
                    enc(destination, Transfer::Linear, 100.),
                    enc(source, Transfer::Linear, 100.),
                )
                .unwrap();
                for (actual, expected) in mul(b.linear, a.linear)
                    .into_iter()
                    .flatten()
                    .zip(IDENTITY.into_iter().flatten())
                {
                    approx(actual, expected, 1e-12);
                }
            }
        }
    }
    #[test]
    fn color_transform_transfer_and_pq_absolute_normalization() {
        approx(Transfer::Srgb.decode(0.5), 0.21404114048223255, 1e-14);
        approx(Transfer::Pq.decode(0.508078421517399) * 10000., 100., 1e-8);
        approx(Transfer::Pq.decode(1.) * 10000., 10000., 1e-8);
        for transfer in [Transfer::Srgb, Transfer::Gamma22, Transfer::Pq] {
            for i in 1..=1000 {
                let x = f64::from(i) / 1000.;
                approx(transfer.encode(transfer.decode(x)), x, 1e-10);
            }
        }
        let hdr = enc(Gamut::Bt2020, Transfer::Pq, 10000.);
        let sdr = enc(Gamut::Srgb, Transfer::Srgb, 100.);
        let t = RgbTransform::new(sdr, hdr).unwrap();
        for v in t.evaluate([1.; 3]).unwrap() {
            approx(v, 0.508078421517399, 1e-10);
        }
        assert!(RgbTransform::new(enc(Gamut::Bt2020, Transfer::Pq, 1000.), sdr).is_err());
        assert!(RgbTransform::new(enc(Gamut::Srgb, Transfer::Linear, f64::NAN), sdr).is_err());
        assert!(t.evaluate([-0.1, 0., 0.]).is_err());
        assert!(matches!(
            RgbTransform::new(hdr, sdr)
                .unwrap()
                .compile_candidate(&inventory(vec![matrix()]), 0.001),
            ColorCompilation::Renderer(ColorFallback::NeedsGamutOrToneMapping)
        ));
    }
    #[test]
    fn color_transform_compiler_prefers_exact_and_fuses_separable_luts() {
        let sdr = enc(Gamut::Srgb, Transfer::Srgb, 100.);
        let linear = enc(Gamut::Srgb, Transfer::Linear, 100.);
        let t = RgbTransform::new(sdr, linear).unwrap();
        let ColorCompilation::Candidate {
            program,
            sampled_stage_error,
        } = t.compile_candidate(&inventory(vec![curve("sRGB EOTF"), lut(1024)]), 0.)
        else {
            panic!("named curve missing");
        };
        assert_eq!(program.blob_count(), 0);
        assert_eq!(sampled_stage_error, 0.);
        let t = RgbTransform::new(sdr, enc(Gamut::Srgb, Transfer::Gamma22, 200.)).unwrap();
        let ColorCompilation::Candidate {
            program,
            sampled_stage_error,
        } = t.compile_candidate(&inventory(vec![lut(2), lut(1024)]), 0.01)
        else {
            panic!("fused LUT missing");
        };
        assert_eq!(program.blob_count(), 1);
        assert!(sampled_stage_error <= 0.01);
        assert!(matches!(
            t.compile_candidate(&inventory(vec![lut(2)]), 1e-6),
            ColorCompilation::Renderer(ColorFallback::NoCompatiblePipeline)
        ));
        assert!(matches!(
            t.compile_candidate(&inventory(vec![lut(1024)]), 0.),
            ColorCompilation::Renderer(_)
        ));
        let id = RgbTransform::new(sdr, sdr).unwrap();
        let ColorCompilation::Candidate { program, .. } =
            id.compile_candidate(&inventory(vec![]), 0.)
        else {
            panic!();
        };
        assert_eq!(program.assignment_count(), 1);
        assert_eq!(program.blob_count(), 0);
    }
    #[test]
    fn color_transform_multistage_respects_hardware_order_and_error_budget() {
        let t = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Srgb, 100.),
            enc(Gamut::Bt2020, Transfer::Srgb, 100.),
        )
        .unwrap();
        assert!(matches!(
            t.compile_candidate(&inventory(vec![lut(1024), matrix(), lut(1024)]), 1e-4),
            ColorCompilation::Renderer(ColorFallback::NoCompatiblePipeline)
        ));
        let inv = inventory(vec![lut(1024), matrix(), lut(2048)]);
        let ColorCompilation::Candidate {
            program,
            sampled_stage_error,
        } = t.compile_candidate(&inv, 1e-4)
        else {
            panic!("ordered pipeline not found");
        };
        assert_eq!(program.blob_count(), 3);
        assert!(sampled_stage_error <= 1e-4);
        assert!(matches!(
            t.compile_candidate(&inventory(vec![matrix(), lut(1024), lut(2048)]), 1e-4),
            ColorCompilation::Renderer(_)
        ));
        // 1024 entries cannot supply arbitrary precision.
        assert!(matches!(
            t.compile_candidate(&inv, 1e-10),
            ColorCompilation::Renderer(_)
        ));
        let t = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Linear, 100.),
            enc(Gamut::Bt2020, Transfer::Linear, 200.),
        )
        .unwrap();
        let ColorCompilation::Candidate { program, .. } =
            t.compile_candidate(&inventory(vec![matrix()]), 0.)
        else {
            panic!();
        };
        assert_eq!(program.blob_count(), 1);
    }
    #[test]
    fn color_transform_hardware_inventory_compiles_unqualified_candidate() {
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let plane = std::env::var("TYPHON_TEST_COLOR_PLANE")
            .unwrap()
            .parse()
            .unwrap();
        let inv =
            PlaneColorPipelines::probe(std::path::Path::new(&path), PlaneId::new(plane).unwrap())
                .unwrap();
        let t = RgbTransform::new(
            enc(Gamut::Srgb, Transfer::Srgb, 100.),
            enc(Gamut::Srgb, Transfer::Linear, 100.),
        )
        .unwrap();
        let ColorCompilation::Candidate {
            program,
            sampled_stage_error,
        } = t.compile_candidate(&inv, 1e-5)
        else {
            panic!("hardware LUT candidate missing");
        };
        eprintln!(
            "plane {plane}: {} assignments, {} blobs, max sampled stage error {sampled_stage_error:.9}; not submitted",
            program.assignment_count(),
            program.blob_count()
        );
        assert!(sampled_stage_error <= 1e-5);
    }
}
