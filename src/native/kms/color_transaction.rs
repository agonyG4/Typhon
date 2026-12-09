//! Session-local immutable color programs and reversible atomic transitions.
//! Discovery, exact transform equivalence, active plane roles and actual
//! TEST_ONLY are external prerequisites. This module grants no validation
//! evidence and never enables a client capability.
use super::color_program::{BoundProgram, ColorBlobIo, ColorProgram, DrmColorBlobIo};
use super::{AtomicKmsError, AtomicKmsErrorKind, AtomicPlaneRole, AtomicRequest, PlaneId};
use crate::core::OutputId;
use std::{os::fd::BorrowedFd, sync::Arc};

const CAPACITY: usize = 4;
const PAYLOAD_BUDGET: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorProgramScope {
    pub output: OutputId,
    pub epoch: u64,
    pub crtc: u32,
    pub plane: PlaneId,
    pub role: AtomicPlaneRole,
    pub fourcc: u32,
    pub modifier: u64,
    pub revision: u64,
}

fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

struct CachedProgram<I: ColorBlobIo> {
    scope: ColorProgramScope,
    session: Arc<()>,
    program: ColorProgram,
    bound: BoundProgram<I>,
}

/// A shared immutable pin. The blob owner survives cache eviction and all
/// stages of a transaction. No raw FD is sent between threads.
pub struct ColorProgramPin<I: ColorBlobIo>(Arc<CachedProgram<I>>);

impl<I: ColorBlobIo> Clone for ColorProgramPin<I> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}
impl<I: ColorBlobIo> ColorProgramPin<I> {
    pub fn scope(&self) -> ColorProgramScope {
        self.0.scope
    }
    pub fn is_bypass(&self) -> bool {
        self.0.program.is_bypass()
    }
    pub fn same_program(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    fn append_to(
        &self,
        request: &mut AtomicRequest,
        role: AtomicPlaneRole,
    ) -> Result<(), AtomicKmsError> {
        self.0.bound.append_to(request, role)
    }
}

/// Bound to the borrowed file description for its entire lifetime.
/// Cache never evicts pinned entries or allocates unbounded detached pins.
/// Drop before releasing the DRM session. This is a preparation-path cache,
/// not a per-frame hashing or blob-upload path.
pub struct ColorProgramCache<I: ColorBlobIo + Clone> {
    io: I,
    session: Arc<()>,
    entries: smallvec::SmallVec<[Arc<CachedProgram<I>>; CAPACITY]>,
    bytes: usize,
}

pub type DrmColorProgramCache<'fd> = ColorProgramCache<DrmColorBlobIo<'fd>>;

impl<'fd> DrmColorProgramCache<'fd> {
    /// Caller must discover the inventory on this same DRM file description.
    /// The lifetime prevents the borrowed file from closing under the blobs.
    pub fn new(fd: BorrowedFd<'fd>) -> Self {
        Self::with_io(DrmColorBlobIo(fd))
    }
}

impl<I: ColorBlobIo + Clone> ColorProgramCache<I> {
    fn with_io(io: I) -> Self {
        Self::with_session(io, Arc::new(()))
    }

    pub(super) fn with_session(io: I, session: Arc<()>) -> Self {
        Self {
            io,
            session,
            entries: Default::default(),
            bytes: 0,
        }
    }
    pub fn get_or_prepare(
        &mut self,
        scope: ColorProgramScope,
        mut program: ColorProgram,
    ) -> Result<ColorProgramPin<I>, AtomicKmsError> {
        if scope.plane != program.plane()
            || scope.epoch == 0
            || scope.crtc == 0
            || scope.role == AtomicPlaneRole::Cursor
        {
            return Err(invalid("color program scope mismatch"));
        }
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.scope == scope && entry.program == program)
        {
            let entry = self.entries.remove(index);
            let pin = ColorProgramPin(Arc::clone(&entry));
            self.entries.push(entry);
            return Ok(pin);
        }
        let bytes = program.payload_bytes();
        if bytes > PAYLOAD_BUDGET {
            return Err(invalid("color cache payload exceeds budget"));
        }
        // Preflight without mutation. A full pinned cache must fail closed,
        // never retain an untracked fifth program or upload a doomed blob.
        let mut count = self.entries.len();
        let mut used = self.bytes;
        for entry in &self.entries {
            if count < CAPACITY && used <= PAYLOAD_BUDGET - bytes {
                break;
            }
            if Arc::strong_count(entry) == 1 {
                count -= 1;
                used -= entry.program.payload_bytes();
            }
        }
        if count >= CAPACITY || used > PAYLOAD_BUDGET - bytes {
            return Err(invalid("color cache has no unpinned capacity"));
        }
        // Evict only unpinned LRU. Enforce memory budget before uploading.
        while self.entries.len() >= CAPACITY || self.bytes > PAYLOAD_BUDGET - bytes {
            let index = self
                .entries
                .iter()
                .position(|entry| Arc::strong_count(entry) == 1)
                .ok_or_else(|| invalid("color cache pin changed"))?;
            let entry = self.entries.remove(index);
            self.bytes -= entry.program.payload_bytes();
        }
        let bound = program.bind(self.io.clone())?;
        let entry = Arc::new(CachedProgram {
            scope,
            session: Arc::clone(&self.session),
            program,
            bound,
        });
        self.bytes += bytes;
        self.entries.push(Arc::clone(&entry));
        Ok(ColorProgramPin(entry))
    }

    /// Retire stale unpinned programs; pinned ones still count against the
    /// budget until every transaction using them has released its ownership.
    pub fn prune(&mut self, current: ColorProgramScope) {
        self.entries.retain(|entry| {
            let keep = Arc::strong_count(entry) > 1
                || (entry.scope.output == current.output
                    && entry.scope.epoch == current.epoch
                    && entry.scope.crtc == current.crtc
                    && entry.scope.revision == current.revision);
            if !keep {
                self.bytes -= entry.program.payload_bytes();
            }
            keep
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTransitionKind {
    Apply,
    Restore,
}

/// Both programs are pinned before admission. The restore plan is explicit
/// whole-pipeline bypass, not an assumption that an FB flip resets colorops.
/// Restore belongs to the *new* primary scope, including framebuffer format.
/// Until the full session has a modern-color contract, do not enqueue this
/// transition into the production worker.
pub struct ColorTransition<I: ColorBlobIo> {
    target: ColorProgramPin<I>,
    restore: ColorProgramPin<I>,
}

impl<I: ColorBlobIo> ColorTransition<I> {
    pub fn new(
        target: ColorProgramPin<I>,
        restore: ColorProgramPin<I>,
    ) -> Result<Self, AtomicKmsError> {
        let a = target.scope();
        let b = restore.scope();
        if !Arc::ptr_eq(&target.0.session, &restore.0.session)
            || a.role != b.role
            || target.is_bypass()
            || !restore.is_bypass()
            || (a.output, a.epoch, a.crtc, a.plane, a.revision)
                != (b.output, b.epoch, b.crtc, b.plane, b.revision)
            || target.0.program.selector() != restore.0.program.selector()
        {
            return Err(invalid(
                "color restore does not match target plane lifetime",
            ));
        }
        Ok(Self { target, restore })
    }
    pub(super) fn belongs_to(&self, session: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.target.0.session, session)
    }

    pub fn scope_for(&self, kind: ColorTransitionKind) -> ColorProgramScope {
        match kind {
            ColorTransitionKind::Apply => self.target.scope(),
            ColorTransitionKind::Restore => self.restore.scope(),
        }
    }

    pub fn same_transition(&self, other: &Self) -> bool {
        self.target.same_program(&other.target) && self.restore.same_program(&other.restore)
    }

    pub(super) fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.target.0.session, &other.target.0.session)
    }

    pub(super) fn root_for(&self, kind: ColorTransitionKind) -> u64 {
        match kind {
            ColorTransitionKind::Apply => self.target.0.program.root(),
            ColorTransitionKind::Restore => 0,
        }
    }

    pub(super) fn selector(&self) -> super::PropertyId {
        self.target.0.program.selector()
    }

    /// TEST_ONLY and real-submit callers append the same immutable program.
    /// This is not an atomic-test proof. The full framebuffer/cursor/overlay
    /// bundle must still be tested, and real submission remains authoritative.
    pub fn append(
        &self,
        kind: ColorTransitionKind,
        expected: ColorProgramScope,
        role: AtomicPlaneRole,
        request: &mut AtomicRequest,
    ) -> Result<(), AtomicKmsError> {
        let pin = match kind {
            ColorTransitionKind::Apply => &self.target,
            ColorTransitionKind::Restore => &self.restore,
        };
        if pin.scope() != expected {
            return Err(invalid("stale color transition scope"));
        }
        if role != expected.role || role == AtomicPlaneRole::Cursor {
            return Err(invalid("cursor color transition unqualified"));
        }
        pin.append_to(request, role)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::kms::color_pipeline::{
        ColorOp, ColorOpKind, ColorPipeline, PlaneColorPipelines,
    };
    use crate::native::kms::color_program::ColorTransformOp;
    use crate::native::kms::{BlobId, DrmObjectKind, PropertyId};
    use std::{cell::RefCell, rc::Rc};
    #[derive(Default)]
    struct State {
        created: u32,
        destroyed: Vec<u32>,
        fail: bool,
    }
    #[derive(Clone, Default)]
    struct FakeIo(Rc<RefCell<State>>);
    impl ColorBlobIo for FakeIo {
        fn create(&self, _: &mut [u8]) -> Result<BlobId, AtomicKmsError> {
            let mut s = self.0.borrow_mut();
            if s.fail {
                return Err(invalid("injected upload failure"));
            }
            s.created += 1;
            Ok(BlobId::new(100 + s.created).unwrap())
        }
        fn destroy(&self, id: BlobId) {
            self.0.borrow_mut().destroyed.push(id.get());
        }
    }
    fn inventory() -> PlaneColorPipelines {
        PlaneColorPipelines {
            plane: PlaneId::new(65).unwrap(),
            selector: PropertyId::new(90).unwrap(),
            rejected_roots: vec![],
            pipelines: vec![ColorPipeline {
                root: 70,
                name: "matrix".into(),
                ops: vec![ColorOp {
                    id: 70,
                    bypass: PropertyId::new(2),
                    kind: ColorOpKind::Matrix3x4 {
                        data: PropertyId::new(3).unwrap(),
                    },
                }],
            }],
        }
    }
    fn scope() -> ColorProgramScope {
        ColorProgramScope {
            output: OutputId::from_raw(1).unwrap(),
            epoch: 2,
            crtc: 42,
            plane: PlaneId::new(65).unwrap(),
            role: AtomicPlaneRole::Primary,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 3,
        }
    }
    fn program(gain: f64) -> ColorProgram {
        ColorProgram::compile(
            &inventory(),
            &[ColorTransformOp::Matrix3x4([
                gain, 0., 0., 0., 0., gain, 0., 0., 0., 0., gain, 0.,
            ])],
        )
        .unwrap()
    }
    #[test]
    fn color_transaction_cache_exact_reuse_and_pinned_capacity() {
        let io = FakeIo::default();
        let mut cache = ColorProgramCache::with_io(io.clone());
        let scope = scope();
        let a = cache.get_or_prepare(scope, program(0.5)).unwrap();
        let again = cache.get_or_prepare(scope, program(0.5)).unwrap();
        assert!(a.same_program(&again));
        assert_eq!(io.0.borrow().created, 1);
        let b = cache.get_or_prepare(scope, program(0.6)).unwrap();
        let c = cache
            .get_or_prepare(
                ColorProgramScope {
                    revision: 4,
                    ..scope
                },
                program(0.5),
            )
            .unwrap();
        let d = cache
            .get_or_prepare(
                ColorProgramScope {
                    modifier: 1,
                    ..scope
                },
                program(0.5),
            )
            .unwrap();
        assert_eq!(io.0.borrow().created, 4);
        assert!(cache.get_or_prepare(scope, program(0.8)).is_err());
        assert_eq!(io.0.borrow().created, 4);
        assert!(io.0.borrow().destroyed.is_empty());
        drop(a);
        drop(again);
        let e = cache.get_or_prepare(scope, program(0.8)).unwrap();
        assert_eq!(io.0.borrow().destroyed, vec![101]);
        assert_eq!(cache.entries.len(), 4);
        assert!(!cache.entries.spilled());
        drop(cache);
        assert_eq!(io.0.borrow().destroyed, vec![101]);
        drop((b, c, d, e));
        assert_eq!(io.0.borrow().destroyed.len(), 5);
    }
    #[test]
    fn color_transaction_restore_is_explicit_and_scoped() {
        let io = FakeIo::default();
        let mut cache = ColorProgramCache::with_io(io.clone());
        let scope = scope();
        let restore_scope = ColorProgramScope {
            fourcc: u32::from_le_bytes(*b"AR24"),
            ..scope
        };
        let target = cache.get_or_prepare(scope, program(0.5)).unwrap();
        let restore = cache
            .get_or_prepare(
                restore_scope,
                ColorProgram::compile(&inventory(), &[]).unwrap(),
            )
            .unwrap();
        let transition = ColorTransition::new(target.clone(), restore.clone()).unwrap();
        let mut test = AtomicRequest::new();
        let mut real = AtomicRequest::new();
        for request in [&mut test, &mut real] {
            transition
                .append(ColorTransitionKind::Apply, scope, scope.role, request)
                .unwrap();
        }
        assert_eq!(test, real);
        assert!(test.touches_object_kind(DrmObjectKind::ColorOp));
        assert_eq!(test.serialize().values, vec![70, 0, 101]);
        let mut recovery = AtomicRequest::new();
        transition
            .append(
                ColorTransitionKind::Restore,
                restore_scope,
                scope.role,
                &mut recovery,
            )
            .unwrap();
        assert_eq!(recovery.serialize().values, vec![0]);
        assert!(!recovery.touches_object_kind(DrmObjectKind::ColorOp));
        let before = recovery.clone();
        assert!(
            transition
                .append(
                    ColorTransitionKind::Apply,
                    ColorProgramScope { epoch: 3, ..scope },
                    scope.role,
                    &mut recovery
                )
                .is_err()
        );
        assert!(
            transition
                .append(
                    ColorTransitionKind::Restore,
                    scope,
                    scope.role,
                    &mut recovery
                )
                .is_err()
        );
        assert!(
            transition
                .append(
                    ColorTransitionKind::Apply,
                    scope,
                    AtomicPlaneRole::Overlay,
                    &mut recovery
                )
                .is_err()
        );
        assert_eq!(before, recovery);
        let mut other_cache = ColorProgramCache::with_io(io.clone());
        let other_restore = other_cache
            .get_or_prepare(
                restore_scope,
                ColorProgram::compile(&inventory(), &[]).unwrap(),
            )
            .unwrap();
        assert!(ColorTransition::new(target.clone(), other_restore).is_err());
        assert!(ColorTransition::new(restore, target).is_err());
    }
    #[test]
    fn color_transaction_prune_keeps_pins_and_upload_failure_is_bounded() {
        let io = FakeIo::default();
        let mut cache = ColorProgramCache::with_io(io.clone());
        let scope = scope();
        let a = cache.get_or_prepare(scope, program(0.5)).unwrap();
        cache.get_or_prepare(scope, program(0.6)).unwrap();
        let current = ColorProgramScope { epoch: 3, ..scope };
        cache.prune(current);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.bytes, 96);
        assert_eq!(io.0.borrow().destroyed, vec![102]);
        io.0.borrow_mut().fail = true;
        assert!(cache.get_or_prepare(current, program(0.7)).is_err());
        assert_eq!(cache.bytes, 96);
        assert!(
            cache
                .get_or_prepare(
                    ColorProgramScope {
                        role: AtomicPlaneRole::Cursor,
                        ..scope
                    },
                    program(0.5)
                )
                .is_err()
        );
        drop(a);
        cache.prune(current);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.bytes, 0);
        assert_eq!(io.0.borrow().destroyed, vec![102, 101]);
    }
    #[test]
    fn color_transaction_cache_budget_counts_pinned_payloads() {
        let io = FakeIo::default();
        let mut cache = ColorProgramCache::with_io(io.clone());
        let mut inv = inventory();
        let size = 65u32;
        inv.pipelines[0].ops[0].kind = ColorOpKind::Lut3d {
            data: PropertyId::new(3).unwrap(),
            size,
            interpolation: 0,
        };
        let entries = vec![[0; 3]; size.pow(3) as usize];
        let compile = || {
            ColorProgram::compile(
                &inv,
                &[ColorTransformOp::Lut3d {
                    size,
                    entries: &entries,
                    interpolation: 0,
                }],
            )
            .unwrap()
        };
        let scope = scope();
        let a = cache.get_or_prepare(scope, compile()).unwrap();
        let b = cache
            .get_or_prepare(
                ColorProgramScope {
                    revision: 4,
                    ..scope
                },
                compile(),
            )
            .unwrap();
        let c = cache
            .get_or_prepare(
                ColorProgramScope {
                    revision: 5,
                    ..scope
                },
                compile(),
            )
            .unwrap();
        assert!(
            cache
                .get_or_prepare(
                    ColorProgramScope {
                        revision: 6,
                        ..scope
                    },
                    compile()
                )
                .is_err()
        );
        assert_eq!(io.0.borrow().created, 3);
        assert_eq!(cache.bytes, 3 * entries.len() * 16);
        drop(a);
        let d = cache
            .get_or_prepare(
                ColorProgramScope {
                    revision: 6,
                    ..scope
                },
                compile(),
            )
            .unwrap();
        assert_eq!(cache.entries.len(), 3);
        assert_eq!(io.0.borrow().destroyed, vec![101]);
        drop((b, c, d));
    }

    #[test]
    fn color_transaction_real_cache_on_separate_fd() {
        use std::os::fd::AsFd;
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let plane = std::env::var("TYPHON_TEST_COLOR_PLANE")
            .unwrap()
            .parse()
            .unwrap();
        let file = PlaneColorPipelines::open_probe_file(std::path::Path::new(&path)).unwrap();
        let inv =
            PlaneColorPipelines::discover_on_enabled_fd(file.as_fd(), PlaneId::new(plane).unwrap())
                .unwrap();
        let mut cache = DrmColorProgramCache::new(file.as_fd());
        let scope = ColorProgramScope {
            plane: inv.plane,
            ..scope()
        };
        let make = || {
            ColorProgram::compile(
                &inv,
                &[ColorTransformOp::Matrix3x4([
                    0.8, 0., 0., 0., 0., 0.8, 0., 0., 0., 0., 0.8, 0.,
                ])],
            )
            .unwrap()
        };
        let a = cache.get_or_prepare(scope, make()).unwrap();
        let b = cache.get_or_prepare(scope, make()).unwrap();
        assert!(a.same_program(&b));
        let bypass = cache
            .get_or_prepare(scope, ColorProgram::compile(&inv, &[]).unwrap())
            .unwrap();
        let transition = ColorTransition::new(a, bypass).unwrap();
        let mut request = AtomicRequest::new();
        transition
            .append(ColorTransitionKind::Apply, scope, scope.role, &mut request)
            .unwrap();
        assert!(request.touches_object_kind(DrmObjectKind::ColorOp));
        let mut restore = AtomicRequest::new();
        transition
            .append(
                ColorTransitionKind::Restore,
                scope,
                scope.role,
                &mut restore,
            )
            .unwrap();
        assert_eq!(restore.serialize().values, vec![0]);
        eprintln!("real color blob reused; apply and restore requests built, no ioctl submission");
    }
}
