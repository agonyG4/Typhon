//! Compile an explicit, ordered color transform to DRM property writes.
//! Only the caller can establish renderer equivalence and KMS qualification.
use super::color_pipeline::{ColorOpUse, ColorRequirement, PlaneColorPipelines};
use super::{AtomicKmsError, AtomicKmsErrorKind, BlobId, PlaneId, PropertyId};
use std::os::fd::BorrowedFd;

/// Bound memory use even for malformed or unusually large driver LUTs.
/// This is a compilation budget, not a hardware limitation.
const MAX_BLOB_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum ColorTransformOp<'a> {
    Curve(&'a str),
    Matrix3x4([f64; 12]),
    Multiplier(f64),
    /// Already sampled in the required input/output domain, no resampling.
    Lut1d {
        entries: &'a [[u32; 3]],
        interpolation: u64,
    },
    /// Red changes fastest, then green, then blue, per DRM UAPI.
    Lut3d {
        size: u32,
        entries: &'a [[u32; 3]],
        interpolation: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColorObject {
    Plane(PlaneId),
    Op(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    Inline(u64),
    Blob(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Write {
    object: ColorObject,
    property: PropertyId,
    value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorProgram {
    plane: PlaneId,
    writes: Vec<Write>,
    blobs: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BoundWrite {
    pub(super) object: ColorObject,
    pub(super) property: PropertyId,
    pub(super) value: u64,
}

fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

/// Linux DRM's sign-magnitude S31.32, not two's complement.
/// Reject overflow and non-finite inputs, canonicalize negative zero.
fn fixed(value: f64) -> Result<u64, AtomicKmsError> {
    let magnitude = (value.abs() * 4294967296.0).round();
    if !magnitude.is_finite() || magnitude >= 9223372036854775808.0 {
        return Err(invalid("color coefficient exceeds S31.32"));
    }
    let magnitude = magnitude as u64;
    Ok(magnitude
        | if magnitude != 0 && value.is_sign_negative() {
            1 << 63
        } else {
            0
        })
}

fn lut_bytes(entries: &[[u32; 3]]) -> Vec<u8> {
    let mut result = Vec::with_capacity(entries.len() * 16);
    for rgb in entries {
        for channel in rgb {
            result.extend(channel.to_ne_bytes());
        }
        result.extend(0u32.to_ne_bytes());
    }
    result
}

impl ColorTransformOp<'_> {
    fn requirement(&self) -> Result<ColorRequirement<'_>, AtomicKmsError> {
        Ok(match self {
            Self::Curve(name) => ColorRequirement::Curve(name),
            Self::Matrix3x4(_) => ColorRequirement::Matrix3x4,
            Self::Multiplier(_) => ColorRequirement::Multiplier,
            Self::Lut1d {
                entries,
                interpolation,
            } => ColorRequirement::Lut1d {
                size: u32::try_from(entries.len())
                    .map_err(|_| invalid("1D LUT length overflow"))?,
                interpolation: *interpolation,
            },
            Self::Lut3d {
                size,
                entries,
                interpolation,
            } => {
                if *size < 2
                    || usize::try_from(*size).ok().and_then(|n| n.checked_pow(3))
                        != Some(entries.len())
                {
                    return Err(invalid("3D LUT length must equal size cubed"));
                }
                ColorRequirement::Lut3d {
                    size: *size,
                    interpolation: *interpolation,
                }
            }
        })
    }

    fn byte_count(&self) -> Result<usize, AtomicKmsError> {
        match self {
            Self::Matrix3x4(_) => Ok(12 * 8),
            Self::Lut1d { entries, .. } | Self::Lut3d { entries, .. } => entries
                .len()
                .checked_mul(16)
                .ok_or_else(|| invalid("LUT byte count overflow")),
            _ => Ok(0),
        }
    }

    fn encode(
        &self,
        choice: Option<u64>,
        blobs: &mut Vec<Vec<u8>>,
    ) -> Result<Value, AtomicKmsError> {
        let bytes = match self {
            Self::Curve(_) => {
                return choice
                    .map(Value::Inline)
                    .ok_or_else(|| invalid("missing curve enum value"));
            }
            Self::Multiplier(gain) => return Ok(Value::Inline(fixed(*gain)?)),
            Self::Matrix3x4(matrix) => {
                let mut bytes = Vec::with_capacity(96);
                for &coefficient in matrix {
                    bytes.extend(fixed(coefficient)?.to_ne_bytes());
                }
                bytes
            }
            Self::Lut1d { entries, .. } | Self::Lut3d { entries, .. } => lut_bytes(entries),
        };
        let index = blobs.len();
        blobs.push(bytes);
        Ok(Value::Blob(index))
    }
}

impl ColorProgram {
    /// Compile all active and bypass writes together, before touching DRM.
    /// No color approximation, implicit transfer function or gamut choice.
    pub fn compile(
        inventory: &PlaneColorPipelines,
        transform: &[ColorTransformOp<'_>],
    ) -> Result<Self, AtomicKmsError> {
        if transform.len() > super::color_pipeline::MAX_OPS {
            return Err(invalid("too many color transform operations"));
        }
        let mut byte_count = 0usize;
        let mut requirements = Vec::with_capacity(transform.len());
        for op in transform {
            requirements.push(op.requirement()?);
            byte_count = byte_count
                .checked_add(op.byte_count()?)
                .filter(|n| *n <= MAX_BLOB_BYTES)
                .ok_or_else(|| invalid("color program exceeds blob budget"))?;
        }
        let plan = inventory
            .select(&requirements)
            .ok_or_else(|| invalid("no exact color pipeline"))?;
        let mut program = Self {
            plane: inventory.plane,
            writes: Vec::new(),
            blobs: Vec::new(),
        };
        program.writes.push(Write {
            object: ColorObject::Plane(plan.plane),
            property: plan.selector,
            value: Value::Inline(u64::from(plan.root)),
        });
        if plan.root == 0 {
            return Ok(program);
        }
        let chain = inventory
            .pipelines
            .iter()
            .find(|chain| chain.root == plan.root)
            .ok_or_else(|| invalid("missing selected pipeline"))?;
        for (op, (id, usage)) in chain.ops.iter().zip(plan.operations) {
            if op.id != id || id == 0 {
                return Err(invalid("invalid selected colorop identity"));
            }
            let object = ColorObject::Op(id);
            match usage {
                ColorOpUse::Bypass => program.writes.push(Write {
                    object,
                    property: op
                        .bypass
                        .ok_or_else(|| invalid("mandatory colorop cannot be bypassed"))?,
                    value: Value::Inline(1),
                }),
                ColorOpUse::Active {
                    requirement,
                    property,
                    enum_value,
                } => {
                    if let Some(bypass) = op.bypass {
                        program.writes.push(Write {
                            object,
                            property: bypass,
                            value: Value::Inline(0),
                        });
                    }
                    let value = transform[requirement].encode(enum_value, &mut program.blobs)?;
                    program.writes.push(Write {
                        object,
                        property,
                        value,
                    });
                }
            }
        }
        Ok(program)
    }

    /// Decode the exact compiled UAPI bytes for the offline numerical
    /// model. This is not a model of a particular GPU's internal precision.
    pub(super) fn model<'a>(
        &'a self,
        inventory: &PlaneColorPipelines,
    ) -> Result<super::color_equivalence::ProgramModel<'a>, AtomicKmsError> {
        use super::color_equivalence::{ModelStage, ProgramModel};
        use super::color_pipeline::ColorOpKind;
        if self.plane != inventory.plane || self.selector() != inventory.selector {
            return Err(invalid("color model inventory mismatch"));
        }
        let mut stages = smallvec::SmallVec::new();
        if self.is_bypass() {
            return Ok(ProgramModel::new(stages));
        }
        let chain = inventory
            .pipelines
            .iter()
            .find(|p| u64::from(p.root) == self.root())
            .ok_or_else(|| invalid("color model root absent"))?;
        let mut consumed = 1;
        for op in &chain.ops {
            let read = |property| {
                self.writes
                    .iter()
                    .find(|w| w.object == ColorObject::Op(op.id) && w.property == property)
                    .map(|w| w.value)
                    .ok_or_else(|| invalid("color model missing assignment"))
            };
            if let Some(bypass) = op.bypass {
                consumed += 1;
                match read(bypass)? {
                    Value::Inline(1) => continue,
                    Value::Inline(0) => {}
                    _ => return Err(invalid("invalid color bypass value")),
                }
            }
            let bytes = |property| match read(property)? {
                Value::Blob(index) => self
                    .blobs
                    .get(index)
                    .map(Vec::as_slice)
                    .ok_or_else(|| invalid("missing color model blob")),
                _ => Err(invalid("color model expected blob")),
            };
            let stage = match &op.kind {
                ColorOpKind::Curve { property, choices } => {
                    let Value::Inline(value) = read(*property)? else {
                        return Err(invalid("invalid curve value"));
                    };
                    let name = choices
                        .iter()
                        .find(|c| c.value == value)
                        .ok_or_else(|| invalid("unknown color model curve"))?;
                    ModelStage::curve(&name.name)
                        .ok_or_else(|| invalid("unsupported curve model"))?
                }
                ColorOpKind::Matrix3x4 { data } => ModelStage::matrix(bytes(*data)?)
                    .ok_or_else(|| invalid("invalid matrix model"))?,
                ColorOpKind::Lut1d {
                    data,
                    size,
                    interpolation: 0,
                } => ModelStage::lut(bytes(*data)?, *size)
                    .ok_or_else(|| invalid("invalid LUT model"))?,
                _ => return Err(invalid("unsupported color stage model")),
            };
            consumed += 1;
            stages.push(stage);
        }
        if consumed != self.writes.len() {
            return Err(invalid("color model has unused assignments"));
        }
        Ok(ProgramModel::new(stages))
    }

    pub fn plane(&self) -> PlaneId {
        self.plane
    }
    pub fn payload_bytes(&self) -> usize {
        self.blobs.iter().map(Vec::len).sum()
    }

    pub(super) fn root(&self) -> u64 {
        match self.writes[0].value {
            Value::Inline(root) => root,
            Value::Blob(_) => unreachable!("selector is inline"),
        }
    }

    pub fn selector(&self) -> PropertyId {
        self.writes[0].property
    }

    pub fn is_bypass(&self) -> bool {
        self.writes.len() == 1 && self.writes[0].value == Value::Inline(0) && self.blobs.is_empty()
    }

    pub fn blob_count(&self) -> usize {
        self.blobs.len()
    }
    pub fn assignment_count(&self) -> usize {
        self.writes.len()
    }

    /// Create immutable kernel property blobs with the lifetime of the exact
    /// DRM file description. No atomic commit is issued here. Re-discover
    /// inventory on that file's device/lifetime before using this method.
    pub fn materialize<'fd>(
        &mut self,
        fd: BorrowedFd<'fd>,
    ) -> Result<MaterializedColorProgram<'fd>, AtomicKmsError> {
        self.bind(DrmColorBlobIo(fd))
    }

    pub(super) fn bind<I: ColorBlobIo>(
        &mut self,
        io: I,
    ) -> Result<BoundProgram<I>, AtomicKmsError> {
        let mut bound = BoundProgram {
            plane: self.plane,
            writes: Vec::with_capacity(self.writes.len()),
            blobs: Vec::with_capacity(self.blobs.len()),
            io,
        };
        for bytes in &mut self.blobs {
            let blob = bound.io.create(bytes)?;
            bound.blobs.push(blob);
        }
        for write in &self.writes {
            let value = match write.value {
                Value::Inline(value) => value,
                Value::Blob(index) => u64::from(bound.blobs[index].get()),
            };
            bound.writes.push(BoundWrite {
                object: write.object,
                property: write.property,
                value,
            });
        }
        Ok(bound)
    }
}

pub trait ColorBlobIo {
    fn create(&self, bytes: &mut [u8]) -> Result<BlobId, AtomicKmsError>;
    fn destroy(&self, id: BlobId);
}

#[derive(Debug, Clone, Copy)]
pub struct DrmColorBlobIo<'fd>(pub(super) BorrowedFd<'fd>);
impl ColorBlobIo for DrmColorBlobIo<'_> {
    fn create(&self, bytes: &mut [u8]) -> Result<BlobId, AtomicKmsError> {
        let blob = drm_ffi::mode::create_property_blob(self.0, bytes).map_err(|error| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::BlobCreation,
                format!("create color blob: {error}"),
            )
            .with_errno(error.raw_os_error())
        })?;
        BlobId::new(blob.blob_id).ok_or_else(|| invalid("zero color blob ID"))
    }
    fn destroy(&self, id: BlobId) {
        let _ = drm_ffi::mode::destroy_property_blob(self.0, id.get());
    }
}

/// A DRM file description kept alive by every queued/confirmed program.
/// Construct from an owned session FD, not a borrowed raw integer.
#[derive(Debug, Clone)]
pub struct OwnedColorBlobIo(pub(super) std::sync::Arc<std::os::fd::OwnedFd>);

impl ColorBlobIo for OwnedColorBlobIo {
    fn create(&self, bytes: &mut [u8]) -> Result<BlobId, AtomicKmsError> {
        use std::os::fd::AsFd;
        DrmColorBlobIo(self.0.as_fd()).create(bytes)
    }
    fn destroy(&self, id: BlobId) {
        use std::os::fd::AsFd;
        DrmColorBlobIo(self.0.as_fd()).destroy(id)
    }
}

pub type MaterializedColorProgram<'fd> = BoundProgram<DrmColorBlobIo<'fd>>;

/// Owns the property blobs. Drop releases every successfully created blob,
/// including a partial failure during materialization. Keep alive through
/// both TEST_ONLY and real commit; kernel references preserve accepted blobs.
pub struct BoundProgram<I: ColorBlobIo> {
    plane: PlaneId,
    writes: Vec<BoundWrite>,
    blobs: Vec<BlobId>,
    io: I,
}

impl<I: ColorBlobIo> BoundProgram<I> {
    pub fn append_to(
        &self,
        request: &mut super::AtomicRequest,
        role: super::AtomicPlaneRole,
    ) -> Result<(), AtomicKmsError> {
        request.append_color_program(self.plane, role, &self.writes)
    }
}

impl<I: ColorBlobIo> Drop for BoundProgram<I> {
    fn drop(&mut self) {
        for &blob in &self.blobs {
            self.io.destroy(blob);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::kms::color_pipeline::{ColorOp, ColorOpKind, ColorPipeline};
    use crate::native::kms::{AtomicPlaneRole, AtomicRequest, DrmObjectKind, DrmPropertyEnum};
    use std::{cell::RefCell, rc::Rc};
    fn id(n: u32) -> PropertyId {
        PropertyId::new(n).unwrap()
    }
    fn inventory() -> PlaneColorPipelines {
        PlaneColorPipelines {
            plane: PlaneId::new(65).unwrap(),
            selector: id(193),
            rejected_roots: Vec::new(),
            pipelines: vec![ColorPipeline {
                root: 70,
                name: "test".into(),
                ops: vec![
                    ColorOp {
                        id: 70,
                        bypass: Some(id(2)),
                        kind: ColorOpKind::Curve {
                            property: id(3),
                            choices: vec![DrmPropertyEnum {
                                value: 42,
                                name: "sRGB EOTF".into(),
                            }],
                        },
                    },
                    ColorOp {
                        id: 71,
                        bypass: Some(id(2)),
                        kind: ColorOpKind::Matrix3x4 { data: id(4) },
                    },
                    ColorOp {
                        id: 72,
                        bypass: Some(id(2)),
                        kind: ColorOpKind::Lut1d {
                            data: id(5),
                            size: 2,
                            interpolation: 0,
                        },
                    },
                    ColorOp {
                        id: 73,
                        bypass: Some(id(2)),
                        kind: ColorOpKind::Multiplier { property: id(6) },
                    },
                    ColorOp {
                        id: 74,
                        bypass: Some(id(2)),
                        kind: ColorOpKind::Lut3d {
                            data: id(7),
                            size: 2,
                            interpolation: 0,
                        },
                    },
                ],
            }],
        }
    }
    fn matrix() -> [f64; 12] {
        [
            1.0, -0.5, 0.0, 0.25, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -0.0,
        ]
    }
    #[derive(Default)]
    struct FakeState {
        created: Vec<Vec<u8>>,
        destroyed: Vec<u32>,
        fail_at: Option<usize>,
    }
    #[derive(Clone, Default)]
    struct FakeIo(Rc<RefCell<FakeState>>);
    impl ColorBlobIo for FakeIo {
        fn create(&self, bytes: &mut [u8]) -> Result<BlobId, AtomicKmsError> {
            let mut state = self.0.borrow_mut();
            if state.fail_at == Some(state.created.len()) {
                return Err(invalid("injected blob failure"));
            }
            state.created.push(bytes.to_vec());
            Ok(BlobId::new(900 + state.created.len() as u32).unwrap())
        }
        fn destroy(&self, id: BlobId) {
            self.0.borrow_mut().destroyed.push(id.get());
        }
    }
    #[test]
    fn color_program_encodes_signed_matrix_and_exact_lut_layout() {
        let inv = inventory();
        let lut = [[0, 1, 2], [u32::MAX, 123, 456]];
        let cube = std::array::from_fn::<_, 8, _>(|i| [i as u32, 2 * i as u32, 3 * i as u32]);
        let mut program = ColorProgram::compile(
            &inv,
            &[
                ColorTransformOp::Curve("sRGB EOTF"),
                ColorTransformOp::Matrix3x4(matrix()),
                ColorTransformOp::Lut1d {
                    entries: &lut,
                    interpolation: 0,
                },
                ColorTransformOp::Multiplier(0.5),
                ColorTransformOp::Lut3d {
                    size: 2,
                    entries: &cube,
                    interpolation: 0,
                },
            ],
        )
        .unwrap();
        assert_eq!(program.blob_count(), 3);
        let encoded: Vec<_> = program.blobs[0]
            .chunks_exact(8)
            .map(|b| u64::from_ne_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(
            encoded,
            [
                1 << 32,
                (1 << 63) | (1 << 31),
                0,
                1 << 30,
                0,
                1 << 32,
                0,
                0,
                0,
                0,
                1 << 32,
                0
            ]
        );
        let encoded: Vec<_> = program.blobs[1]
            .chunks_exact(4)
            .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(encoded, [0, 1, 2, 0, u32::MAX, 123, 456, 0]);
        assert_eq!(program.blobs[2].len(), 8 * 16);
        let io = FakeIo::default();
        let bound = program.bind(io.clone()).unwrap();
        let mut request = AtomicRequest::new();
        bound
            .append_to(&mut request, AtomicPlaneRole::Primary)
            .unwrap();
        assert!(request.touches_object_kind(DrmObjectKind::ColorOp));
        let serialized = request.serialize();
        assert_eq!(serialized.objects, vec![65, 70, 71, 72, 73, 74]);
        assert_eq!(serialized.property_counts, vec![1, 2, 2, 2, 2, 2]);
        assert_eq!(
            serialized.values,
            vec![70, 0, 42, 0, 901, 0, 902, 0, 1 << 31, 0, 903]
        );
        let prior = request.clone();
        assert!(
            bound
                .append_to(&mut request, AtomicPlaneRole::Primary)
                .is_err()
        );
        assert_eq!(request, prior);
        assert!(io.0.borrow().destroyed.is_empty());
        drop(bound);
        assert_eq!(io.0.borrow().destroyed, vec![901, 902, 903]);
    }
    #[test]
    fn color_program_rolls_back_partial_blob_failure_and_explicitly_bypasses() {
        let inv = inventory();
        let lut = [[0; 3]; 2];
        let mut program = ColorProgram::compile(
            &inv,
            &[
                ColorTransformOp::Matrix3x4(matrix()),
                ColorTransformOp::Lut1d {
                    entries: &lut,
                    interpolation: 0,
                },
            ],
        )
        .unwrap();
        let io = FakeIo::default();
        io.0.borrow_mut().fail_at = Some(1);
        assert!(program.bind(io.clone()).is_err());
        assert_eq!(io.0.borrow().destroyed, vec![901]);
        let mut program =
            ColorProgram::compile(&inv, &[ColorTransformOp::Matrix3x4(matrix())]).unwrap();
        let bound = program.bind(FakeIo::default()).unwrap();
        let mut request = AtomicRequest::new();
        bound
            .append_to(&mut request, AtomicPlaneRole::Overlay)
            .unwrap();
        assert_eq!(request.serialize().values, vec![70, 1, 0, 901, 1, 1, 1]);
        let mut bypass = ColorProgram::compile(&inv, &[]).unwrap();
        assert_eq!(bypass.blob_count(), 0);
        let mut request = AtomicRequest::new();
        bypass
            .bind(FakeIo::default())
            .unwrap()
            .append_to(&mut request, AtomicPlaneRole::Overlay)
            .unwrap();
        assert_eq!(request.serialize().values, vec![0]);
    }
    #[test]
    fn color_program_rejects_invalid_coefficients_and_lut_shape() {
        for n in [
            f64::NAN,
            f64::INFINITY,
            -f64::INFINITY,
            2147483648.0,
            -2147483648.0,
        ] {
            assert!(fixed(n).is_err());
            let mut matrix = matrix();
            matrix[0] = n;
            assert!(
                ColorProgram::compile(&inventory(), &[ColorTransformOp::Matrix3x4(matrix)])
                    .is_err()
            );
        }
        assert_eq!(fixed(-0.0).unwrap(), 0);
        assert!(
            ColorProgram::compile(
                &inventory(),
                &[ColorTransformOp::Lut1d {
                    entries: &[[0; 3]; 3],
                    interpolation: 0
                }]
            )
            .is_err()
        );
        assert!(
            ColorProgram::compile(
                &inventory(),
                &[ColorTransformOp::Lut3d {
                    size: 2,
                    entries: &[[0; 3]; 7],
                    interpolation: 0
                }]
            )
            .is_err()
        );
        assert!(
            ColorProgram::compile(
                &inventory(),
                &[ColorTransformOp::Lut3d {
                    size: u32::MAX,
                    entries: &[],
                    interpolation: 0
                }]
            )
            .is_err()
        );
    }
    #[test]
    fn color_program_hardware_blob_roundtrip() {
        use std::os::fd::AsFd;
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let plane = std::env::var("TYPHON_TEST_COLOR_PLANE")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        let inventory =
            PlaneColorPipelines::probe(std::path::Path::new(&path), PlaneId::new(plane).unwrap())
                .unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut program =
            ColorProgram::compile(&inventory, &[ColorTransformOp::Matrix3x4(matrix())]).unwrap();
        let bound = program.materialize(file.as_fd()).unwrap();
        let id = bound.blobs[0];
        assert_eq!(
            super::super::property_blob(file.as_fd(), id.get()).unwrap(),
            program.blobs[0]
        );
        let mut request = AtomicRequest::new();
        bound
            .append_to(&mut request, AtomicPlaneRole::Primary)
            .unwrap();
        assert!(request.serialize().values.contains(&u64::from(id.get())));
        drop(bound);
        // No commit took a reference: the creator's destruction removes it.
        assert!(super::super::property_blob(file.as_fd(), id.get()).is_err());
        eprintln!(
            "plane {plane}: 96-byte CTM blob create/read/destroy passed; no atomic submission"
        );
    }
}
