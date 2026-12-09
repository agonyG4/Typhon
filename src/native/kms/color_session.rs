//! Read-only inventory and guarded modern-color bundle construction.
//! The production session must not opt into the modern API until every
//! modeset, cursor, overlay and restore path implements its contract.
use super::color_pipeline::PlaneColorPipelines;
use super::color_program::{ColorBlobIo, DrmColorBlobIo};
use super::color_transaction::{
    ColorProgramCache, ColorProgramScope, ColorTransition, ColorTransitionKind,
    DrmColorProgramCache,
};
use super::{
    AtomicKmsError, AtomicKmsErrorKind, AtomicPlaneRole, AtomicRequest, AtomicSubmission,
    DrmObjectKind, DrmProperty, PlaneId, PlanePropertyId, PropertyId,
};
use std::{os::fd::BorrowedFd, sync::Arc};

const MAX_PLANES: usize = 64;

fn invalid(detail: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::InvalidPolicy, detail)
}

#[derive(Debug, Clone)]
pub struct ColorPlaneBaseline {
    pub plane: PlaneId,
    pub role: AtomicPlaneRole,
    pub framebuffer: PropertyId,
    pub selector: Option<PropertyId>,
    pub initial_root: u64,
    roots: Vec<u64>,
    legacy: [Option<PropertyId>; 2],
    exposed: Vec<PropertyId>,
}

impl ColorPlaneBaseline {
    fn parse(plane: PlaneId, props: &[DrmProperty]) -> Result<Self, AtomicKmsError> {
        for (index, prop) in props.iter().enumerate() {
            if props[..index]
                .iter()
                .any(|other| other.id() == prop.id() || other.name() == prop.name())
            {
                return Err(invalid("ambiguous plane property inventory"));
            }
        }
        let get = |name: &str| props.iter().find(|p| p.name() == name);
        let role = match get("type").map(|p| p.value) {
            Some(0) => AtomicPlaneRole::Overlay,
            Some(1) => AtomicPlaneRole::Primary,
            Some(2) => AtomicPlaneRole::Cursor,
            _ => return Err(invalid("unknown plane role in color inventory")),
        };
        let selector = get("COLOR_PIPELINE");
        if selector.is_some_and(|p| !p.enums.iter().any(|e| e.value == 0)) {
            return Err(invalid("color selector lacks bypass"));
        }
        Ok(Self {
            plane,
            role,
            framebuffer: get("FB_ID")
                .ok_or_else(|| invalid("plane lacks framebuffer property"))?
                .id(),
            selector: selector.map(DrmProperty::id),
            initial_root: selector.map_or(0, |p| p.value),
            roots: selector.map_or_else(Vec::new, |p| p.enums.iter().map(|e| e.value).collect()),
            exposed: props.iter().map(DrmProperty::id).collect(),
            legacy: [
                get("COLOR_ENCODING").map(DrmProperty::id),
                get("COLOR_RANGE").map(DrmProperty::id),
            ],
        })
    }
}

#[derive(Debug)]
pub struct ColorSessionInventory {
    planes: Vec<ColorPlaneBaseline>,
}

impl ColorSessionInventory {
    fn discover_with(
        ids: &[u32],
        mut query: impl FnMut(u32) -> Result<Vec<DrmProperty>, AtomicKmsError>,
    ) -> Result<Self, AtomicKmsError> {
        if ids.is_empty() || ids.len() > MAX_PLANES {
            return Err(invalid("invalid color plane inventory size"));
        }
        let mut planes = Vec::with_capacity(ids.len());
        for &id in ids {
            let plane = PlaneId::new(id).ok_or_else(|| invalid("invalid color plane ID"))?;
            if planes.iter().any(|p: &ColorPlaneBaseline| p.plane == plane) {
                return Err(invalid("duplicate color plane ID"));
            }
            planes.push(ColorPlaneBaseline::parse(plane, &query(id)?)?);
        }
        if !planes.iter().any(|p| p.selector.is_some()) {
            return Err(invalid("modern color API unavailable on this FD"));
        }
        Ok(Self { planes })
    }

    pub fn planes(&self) -> &[ColorPlaneBaseline] {
        &self.planes
    }

    /// Non-bypass inherited state needs a complete colorop snapshot and
    /// blob ownership; a selector-only snapshot cannot restore it.
    pub fn identity_baseline(&self) -> bool {
        self.planes.iter().all(|p| p.initial_root == 0)
    }

    fn append_bundle<I: ColorBlobIo>(
        &self,
        session: &Arc<()>,
        base: &AtomicRequest,
        change: Option<(&ColorTransition<I>, ColorTransitionKind, ColorProgramScope)>,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        self.append_bundle_many(session, base, change.as_slice())
    }

    /// Every touched plane either receives its exact program or explicit
    /// bypass. No independent partial request can escape on failure.
    fn append_bundle_many<I: ColorBlobIo>(
        &self,
        session: &Arc<()>,
        base: &AtomicRequest,
        changes: &[(&ColorTransition<I>, ColorTransitionKind, ColorProgramScope)],
    ) -> Result<AtomicRequest, AtomicKmsError> {
        if changes.len() > 8 {
            return Err(invalid("too many plane color transitions"));
        }
        if !self.identity_baseline() || base.touches_object_kind(DrmObjectKind::ColorOp) {
            return Err(invalid("unqualified inherited or prewritten color state"));
        }
        let mut touched = smallvec::SmallVec::<[PlaneId; 8]>::new();
        for (id, role, property, _) in base.plane_writes() {
            let p = self
                .planes
                .iter()
                .find(|p| p.plane == id)
                .ok_or_else(|| invalid("plane absent from color inventory"))?;
            if !p.exposed.iter().any(|id| id.get() == property)
                || role != p.role
                || p.legacy
                    .iter()
                    .flatten()
                    .any(|legacy| legacy.get() == property)
                || p.selector
                    .is_some_and(|selector| selector.get() == property)
            {
                return Err(invalid("legacy, duplicate or mismatched color assignment"));
            }
            if !touched.contains(&id) {
                touched.push(id);
            }
        }
        let mut request = base.clone();
        for (index, &(transition, kind, scope)) in changes.iter().enumerate() {
            if changes[..index].iter().any(|(_, _, previous)| {
                previous.plane == scope.plane
                    || (
                        previous.output,
                        previous.epoch,
                        previous.crtc,
                        previous.revision,
                    ) != (scope.output, scope.epoch, scope.crtc, scope.revision)
            }) {
                return Err(invalid("duplicate plane or mixed color output lifetime"));
            }
            let plane = self
                .planes
                .iter()
                .find(|p| p.plane == scope.plane && p.role == scope.role)
                .ok_or_else(|| invalid("transition plane absent from session"))?;
            if !transition.belongs_to(session)
                || plane.selector != Some(transition.selector())
                || !plane.roots.contains(&transition.root_for(kind))
                || !base.plane_writes().any(|(id, role, prop, value)| {
                    id == scope.plane
                        && role == scope.role
                        && prop == plane.framebuffer.get()
                        && value != 0
                })
            {
                return Err(invalid(
                    "color transition requires matching session and plane framebuffer write",
                ));
            }
            transition.append(kind, scope, scope.role, &mut request)?;
        }
        // Explicit identity on every other plane modified by this bundle.
        // Untouched planes are NOT modified. This path is synchronous only.
        for id in touched {
            if changes.iter().any(|(_, _, scope)| scope.plane == id) {
                continue;
            }
            let p = self.planes.iter().find(|p| p.plane == id).unwrap();
            if let Some(selector) = p.selector {
                let property = PlanePropertyId(selector);
                match p.role {
                    AtomicPlaneRole::Primary => request.set_plane(id, property, 0)?,
                    AtomicPlaneRole::Overlay => request.set_overlay_plane(id, property, 0)?,
                    AtomicPlaneRole::Cursor => request.set_cursor_plane(id, property, 0)?,
                }
            }
        }
        Ok(request)
    }
}

/// Borrowed session token. Discover only after caps were configured on this
/// exact file description. No mutation of client caps in this constructor.
pub struct ModernColorSession<'fd> {
    fd: BorrowedFd<'fd>,
    identity: Arc<()>,
    inventory: ColorSessionInventory,
}

impl<'fd> ModernColorSession<'fd> {
    pub fn discover(fd: BorrowedFd<'fd>) -> Result<Self, AtomicKmsError> {
        let mut ids = Vec::new();
        drm_ffi::mode::get_plane_resources(fd, Some(&mut ids)).map_err(|e| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::MissingObject,
                format!("color plane inventory: {e}"),
            )
        })?;
        let inventory = ColorSessionInventory::discover_with(&ids, |id| {
            super::object_properties(fd, id, drm_sys::DRM_MODE_OBJECT_PLANE)
        })?;
        if !inventory.identity_baseline() {
            return Err(invalid(
                "inherited non-bypass color state cannot yet be restored",
            ));
        }
        Ok(Self {
            fd,
            identity: Arc::new(()),
            inventory,
        })
    }
    pub fn inventory(&self) -> &ColorSessionInventory {
        &self.inventory
    }
    pub fn discover_pipeline(&self, plane: PlaneId) -> Result<PlaneColorPipelines, AtomicKmsError> {
        if !self
            .inventory
            .planes
            .iter()
            .any(|p| p.plane == plane && p.selector.is_some())
        {
            return Err(invalid("plane lacks session color pipeline"));
        }
        PlaneColorPipelines::discover_on_enabled_fd(self.fd, plane)
    }
    pub fn cache(&self) -> DrmColorProgramCache<'fd> {
        ColorProgramCache::with_session(DrmColorBlobIo(self.fd), Arc::clone(&self.identity))
    }
    pub fn prepare<'a>(
        &'a self,
        base: &AtomicRequest,
        transition: Option<(
            &'a ColorTransition<DrmColorBlobIo<'fd>>,
            ColorTransitionKind,
            ColorProgramScope,
        )>,
    ) -> Result<PreparedColorBundle<'a, 'fd>, AtomicKmsError> {
        let request = self
            .inventory
            .append_bundle(&self.identity, base, transition)?;
        Ok(PreparedColorBundle {
            session: self,
            request,
            _transition: transition.map(|(t, _, _)| t),
        })
    }
}

/// Carries the borrow of the actual blob pins until TEST_ONLY completes.
/// No real-submit API until physical color, state restoration and worker
/// acknowledgement are integrated. Never reuse the result as cache evidence.
pub struct PreparedColorBundle<'a, 'fd> {
    session: &'a ModernColorSession<'fd>,
    request: AtomicRequest,
    _transition: Option<&'a ColorTransition<DrmColorBlobIo<'fd>>>,
}

impl PreparedColorBundle<'_, '_> {
    pub fn inspect(&self) -> &AtomicRequest {
        &self.request
    }

    pub fn test_only(&self) -> Result<(), AtomicKmsError> {
        let submission = AtomicSubmission::test_only(self.request.clone());
        super::submit_atomic(
            self.session.fd,
            &submission,
            AtomicKmsErrorKind::TestOnlyRejected,
            "modern color combined TEST_ONLY",
        )
    }
}

/// Owned equivalent of the borrowed discovery token. Designed for transfer
/// to a future modern executor; the owned FD stays alive as long as any
/// color blob pin exists. The caller must quiesce and release all pins before
/// relinquishing the DRM master/session. This does not enable client caps.
pub struct OwnedModernColorSession {
    fd: Arc<std::os::fd::OwnedFd>,
    identity: Arc<()>,
    inventory: ColorSessionInventory,
    accepted_roots: std::sync::Mutex<AcceptedColorRoots>,
    pub(super) commit_gate: std::sync::Mutex<()>,
    pub(super) power: std::sync::Mutex<super::color_lifecycle::ModernPowerState>,
    pub(super) common_ctm: std::sync::Mutex<Option<super::color_lifecycle::OwnedCtmValue>>,

    // Mutated only under exclusive Arc ownership at a blocking lifecycle
    // boundary. An executor holding this session prevents reconfiguration.
    pub(super) active_output: Option<super::color_lifecycle::ActiveColorOutput>,
}

pub type OwnedColorTransition = ColorTransition<super::color_program::OwnedColorBlobIo>;

/// A complete set of explicitly programmed planes for one primary flip.
/// Empty sets use None at the caller; the legacy job remains one pointer.
#[derive(Clone)]
pub struct OwnedPlaneColorChange {
    pub transition: Arc<OwnedColorTransition>,
    pub kind: ColorTransitionKind,
}
impl OwnedPlaneColorChange {
    pub fn scope(&self) -> ColorProgramScope {
        self.transition.scope_for(self.kind)
    }
}
pub struct OwnedColorBatch {
    changes: Box<[OwnedPlaneColorChange]>,
}
impl OwnedColorBatch {
    pub fn new(mut changes: Vec<OwnedPlaneColorChange>) -> Result<Self, AtomicKmsError> {
        if changes.is_empty() || changes.len() > 8 {
            return Err(invalid("invalid plane color batch size"));
        }
        changes.sort_unstable_by_key(|change| change.scope().plane.get());
        let first = changes[0].scope();
        for (i, change) in changes.iter().enumerate() {
            let scope = change.scope();
            if !changes[0].transition.same_session(&change.transition)
                || scope.role == AtomicPlaneRole::Cursor
                || (scope.output, scope.epoch, scope.crtc, scope.revision)
                    != (first.output, first.epoch, first.crtc, first.revision)
                || (i > 0 && changes[i - 1].scope().plane == scope.plane)
                || (scope.role == AtomicPlaneRole::Primary
                    && changes[..i]
                        .iter()
                        .any(|p| p.scope().role == AtomicPlaneRole::Primary))
            {
                return Err(invalid("invalid plane color batch scope"));
            }
        }
        Ok(Self {
            changes: changes.into_boxed_slice(),
        })
    }
    pub fn changes(&self) -> &[OwnedPlaneColorChange] {
        &self.changes
    }
    pub fn primary(&self) -> Option<&OwnedPlaneColorChange> {
        self.changes
            .iter()
            .find(|change| change.scope().role == AtomicPlaneRole::Primary)
    }
}

/// Retain two bounded sets of accepted selector roots. Before pageflip
/// either set may still be visible. These are authority checks, not
/// physical completion evidence and not blob ownership.
#[derive(Default)]
struct AcceptedColorRoots {
    current: smallvec::SmallVec<[(PlaneId, u64); 8]>,
    previous: smallvec::SmallVec<[(PlaneId, u64); 8]>,
}
impl AcceptedColorRoots {
    fn accepts(&self, plane: PlaneId, root: u64) -> bool {
        root == 0 || self.current.contains(&(plane, root)) || self.previous.contains(&(plane, root))
    }
    fn replace(&mut self, batch: Option<&OwnedColorBatch>) {
        self.previous = std::mem::take(&mut self.current);
        if let Some(batch) = batch {
            self.current
                .extend(batch.changes().iter().filter_map(|change| {
                    let root = change.transition.root_for(change.kind);
                    (root != 0).then_some((change.scope().plane, root))
                }));
        }
    }
}

impl OwnedModernColorSession {
    pub(super) fn fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fd.as_fd()
    }

    pub(super) fn blob_io(&self) -> super::color_program::OwnedColorBlobIo {
        super::color_program::OwnedColorBlobIo(Arc::clone(&self.fd))
    }

    pub(super) fn prepare_identity(
        &self,
        base: &AtomicRequest,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        self.inventory
            .append_bundle::<super::color_program::OwnedColorBlobIo>(&self.identity, base, None)
    }

    pub(super) fn accepts_root(&self, plane: PlaneId, root: u64) -> bool {
        if root == 0 {
            return true;
        }
        self.accepted_roots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accepts(plane, root)
    }
    pub(super) fn record_accepted_batch(&self, batch: Option<&OwnedColorBatch>) {
        self.accepted_roots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(batch);
    }
    pub(super) fn reset_accepted_roots(&self) {
        *self
            .accepted_roots
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Default::default();
    }

    pub(super) fn powered_generation(&self) -> Result<u64, AtomicKmsError> {
        self.power
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .powered_generation()
    }

    pub(super) fn identity(&self) -> &Arc<()> {
        &self.identity
    }

    pub(super) fn inventory(&self) -> &ColorSessionInventory {
        &self.inventory
    }

    pub fn discover(fd: std::os::fd::OwnedFd) -> Result<Self, AtomicKmsError> {
        use std::os::fd::AsFd;
        let session = ModernColorSession::discover(fd.as_fd())?;
        let ModernColorSession {
            inventory,
            identity,
            ..
        } = session;
        Ok(Self {
            fd: Arc::new(fd),
            identity,
            inventory,
            accepted_roots: Default::default(),
            commit_gate: Default::default(),
            power: Default::default(),
            common_ctm: Default::default(),
            active_output: None,
        })
    }

    pub fn discover_pipeline(&self, plane: PlaneId) -> Result<PlaneColorPipelines, AtomicKmsError> {
        use std::os::fd::AsFd;
        if !self
            .inventory
            .planes
            .iter()
            .any(|p| p.plane == plane && p.selector.is_some())
        {
            return Err(invalid("plane lacks session color pipeline"));
        }
        PlaneColorPipelines::discover_on_enabled_fd(self.fd.as_fd(), plane)
    }

    pub fn cache(&self) -> ColorProgramCache<super::color_program::OwnedColorBlobIo> {
        ColorProgramCache::with_session(
            super::color_program::OwnedColorBlobIo(Arc::clone(&self.fd)),
            Arc::clone(&self.identity),
        )
    }

    /// Combined primary and overlay color programs. Caller must retain
    /// every pin through submission and its matching physical pageflip.
    /// This only constructs assignments; it grants no submit authority.
    pub fn prepare_many(
        &self,
        base: &AtomicRequest,
        changes: &[(
            &OwnedColorTransition,
            ColorTransitionKind,
            ColorProgramScope,
        )],
    ) -> Result<AtomicRequest, AtomicKmsError> {
        self.inventory
            .append_bundle_many(&self.identity, base, changes)
    }

    /// Build from the *final* base request (after cursor/overlay decisions).
    /// No real-submit API until the complete modern executor is wired.
    pub fn prepare(
        &self,
        base: &AtomicRequest,
        transition: &OwnedColorTransition,
        kind: ColorTransitionKind,
        scope: ColorProgramScope,
    ) -> Result<AtomicRequest, AtomicKmsError> {
        self.inventory
            .append_bundle(&self.identity, base, Some((transition, kind, scope)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::OutputId;
    use crate::native::kms::color_pipeline::{ColorOp, ColorOpKind, ColorPipeline};
    use crate::native::kms::color_program::{ColorProgram, ColorTransformOp};
    use crate::native::kms::{BlobId, DrmPropertyEnum, FramebufferId};
    use std::cell::Cell;
    use std::rc::Rc;
    fn id(n: u32) -> PropertyId {
        PropertyId::new(n).unwrap()
    }
    fn props(role: u64, root: Option<u64>) -> Vec<DrmProperty> {
        let mut p = vec![
            DrmProperty::new(id(1), "type", role),
            DrmProperty::new(id(2), "FB_ID", 0),
            DrmProperty::new(id(3), "CRTC_ID", 0),
            DrmProperty::new(id(5), "COLOR_RANGE", 0),
        ];
        if let Some(root) = root {
            p.push(DrmProperty::with_metadata(
                id(4),
                "COLOR_PIPELINE",
                root,
                vec![],
                vec![
                    DrmPropertyEnum {
                        value: 0,
                        name: "Bypass".into(),
                    },
                    DrmPropertyEnum {
                        value: 70,
                        name: "Matrix".into(),
                    },
                    DrmPropertyEnum {
                        value: 71,
                        name: "Matrix2".into(),
                    },
                ],
            ));
        }
        p
    }
    fn inventory() -> ColorSessionInventory {
        ColorSessionInventory::discover_with(&[65, 66, 67], |id| {
            Ok(match id {
                65 => props(1, Some(0)),
                66 => props(0, Some(0)),
                67 => props(2, None),
                _ => unreachable!(),
            })
        })
        .unwrap()
    }
    #[derive(Clone, Default)]
    struct FakeIo(Rc<Cell<u32>>);
    impl ColorBlobIo for FakeIo {
        fn create(&self, _: &mut [u8]) -> Result<BlobId, AtomicKmsError> {
            self.0.set(self.0.get() + 1);
            Ok(BlobId::new(100 + self.0.get()).unwrap())
        }
        fn destroy(&self, _: BlobId) {}
    }
    fn bundle() -> AtomicRequest {
        let mut request = AtomicRequest::primary_flip(
            PlaneId::new(65).unwrap(),
            PlanePropertyId(id(2)),
            FramebufferId::new(80).unwrap(),
        )
        .unwrap();
        request
            .set_overlay_plane(PlaneId::new(66).unwrap(), PlanePropertyId(id(2)), 81)
            .unwrap();
        request
            .set_cursor_plane(PlaneId::new(67).unwrap(), PlanePropertyId(id(2)), 82)
            .unwrap();
        request
    }
    fn transition(session: Arc<()>) -> (ColorTransition<FakeIo>, ColorProgramScope) {
        transition_for(session, 65, AtomicPlaneRole::Primary, 70, FakeIo::default())
    }
    fn transition_for(
        session: Arc<()>,
        plane: u32,
        role: AtomicPlaneRole,
        root: u32,
        io: FakeIo,
    ) -> (ColorTransition<FakeIo>, ColorProgramScope) {
        let inventory = PlaneColorPipelines {
            plane: PlaneId::new(plane).unwrap(),
            selector: id(4),
            rejected_roots: vec![],
            pipelines: vec![ColorPipeline {
                root,
                name: "matrix".into(),
                ops: vec![ColorOp {
                    id: root,
                    bypass: Some(id(20)),
                    kind: ColorOpKind::Matrix3x4 { data: id(21) },
                }],
            }],
        };
        let scope = ColorProgramScope {
            output: OutputId::from_raw(1).unwrap(),
            epoch: 2,
            crtc: 42,
            plane: inventory.plane,
            role,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 2,
        };
        let mut cache = ColorProgramCache::with_session(io, session);
        let target = cache
            .get_or_prepare(
                scope,
                ColorProgram::compile(&inventory, &[ColorTransformOp::Matrix3x4([0.5; 12])])
                    .unwrap(),
            )
            .unwrap();
        let restore = cache
            .get_or_prepare(scope, ColorProgram::compile(&inventory, &[]).unwrap())
            .unwrap();
        (ColorTransition::new(target, restore).unwrap(), scope)
    }
    #[test]
    fn accepted_color_roots_are_bounded_and_plane_specific() {
        let p = PlaneId::new(65).unwrap();
        let o = PlaneId::new(66).unwrap();
        let mut roots = AcceptedColorRoots::default();
        assert!(roots.accepts(p, 0));
        assert!(!roots.accepts(p, 70));
        roots.current.push((p, 70));
        roots.current.push((o, 71));
        assert!(roots.accepts(o, 71));
        assert!(!roots.accepts(p, 71));
        roots.replace(None);
        assert!(roots.accepts(p, 70)); // old state may still be displayed
        roots.replace(None);
        assert!(!roots.accepts(p, 70));
        assert!(!roots.accepts(o, 71));
    }

    #[test]
    fn color_session_owned_batch_real_overlay_and_primary_pins() {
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
        let session = OwnedModernColorSession::discover(file.into()).unwrap();
        let overlay = session
            .inventory()
            .planes()
            .iter()
            .find(|p| p.role == AtomicPlaneRole::Overlay && p.selector.is_some())
            .unwrap()
            .plane;
        let mut cache = session.cache();
        let mut changes = Vec::new();
        let mut base = AtomicRequest::new();
        for (id, role) in [
            (plane, AtomicPlaneRole::Primary),
            (overlay, AtomicPlaneRole::Overlay),
        ] {
            let inventory = session.discover_pipeline(id).unwrap();
            let scope = ColorProgramScope {
                output: OutputId::from_raw(1).unwrap(),
                epoch: 2,
                crtc: 42,
                plane: id,
                role,
                fourcc: u32::from_le_bytes(*b"XR24"),
                modifier: 0,
                revision: 2,
            };
            let a = cache
                .get_or_prepare(
                    scope,
                    ColorProgram::compile(&inventory, &[ColorTransformOp::Matrix3x4([0.5; 12])])
                        .unwrap(),
                )
                .unwrap();
            let b = cache
                .get_or_prepare(scope, ColorProgram::compile(&inventory, &[]).unwrap())
                .unwrap();
            changes.push(OwnedPlaneColorChange {
                transition: Arc::new(OwnedColorTransition::new(a, b).unwrap()),
                kind: ColorTransitionKind::Apply,
            });
            let prop = PlanePropertyId(
                session
                    .inventory()
                    .planes()
                    .iter()
                    .find(|p| p.plane == id)
                    .unwrap()
                    .framebuffer,
            );
            match role {
                AtomicPlaneRole::Primary => base.set_plane(id, prop, 1).unwrap(),
                AtomicPlaneRole::Overlay => base.set_overlay_plane(id, prop, 2).unwrap(),
                _ => unreachable!(),
            }
        }
        assert!(OwnedColorBatch::new(vec![changes[0].clone(), changes[0].clone()]).is_err());
        let batch = OwnedColorBatch::new(changes).unwrap();
        assert_eq!(batch.changes().len(), 2);
        assert_eq!(batch.primary().unwrap().scope().plane, plane);
        let changes: smallvec::SmallVec<[_; 8]> = batch
            .changes()
            .iter()
            .map(|c| (c.transition.as_ref(), c.kind, c.scope()))
            .collect();
        let request = session.prepare_many(&base, &changes).unwrap();
        assert!(request.touches_object_kind(DrmObjectKind::ColorOp));
        assert_eq!(
            request.plane_writes().filter(|(_, _, _, v)| *v > 2).count(),
            2
        );
        session.record_accepted_batch(Some(&batch));
        for c in batch.changes() {
            assert!(session.accepts_root(c.scope().plane, c.transition.root_for(c.kind)));
        }
        session.reset_accepted_roots();
        for c in batch.changes() {
            assert!(!session.accepts_root(c.scope().plane, c.transition.root_for(c.kind)));
        }
        eprintln!(
            "real primary {} and overlay {} color programs prepared; no ioctl submission",
            plane.get(),
            overlay.get()
        );
    }

    #[test]
    fn color_session_multiple_planes_are_scoped_and_atomic() {
        let inv = inventory();
        let session = Arc::new(());
        let io = FakeIo::default();
        let (primary, p) = transition_for(
            session.clone(),
            65,
            AtomicPlaneRole::Primary,
            70,
            io.clone(),
        );
        let (overlay, o) = transition_for(
            session.clone(),
            66,
            AtomicPlaneRole::Overlay,
            71,
            io.clone(),
        );
        let base = bundle();
        let both = [
            (&primary, ColorTransitionKind::Apply, p),
            (&overlay, ColorTransitionKind::Apply, o),
        ];
        let request = inv.append_bundle_many(&session, &base, &both).unwrap();
        assert_eq!(request.assignment_count(), 9);
        assert!(
            request
                .plane_writes()
                .any(|(id, _, prop, v)| id == o.plane && prop == 4 && v == 71)
        );
        assert!(
            request
                .plane_writes()
                .any(|(id, _, prop, v)| id == p.plane && prop == 4 && v == 70)
        );
        assert_eq!(
            request,
            inv.append_bundle_many(&session, &base, &[both[1], both[0]])
                .unwrap()
        );
        assert!(
            inv.append_bundle_many(&session, &base, &[both[0], both[0]])
                .is_err()
        );
        assert!(
            inv.append_bundle_many(
                &session,
                &base,
                &[
                    both[0],
                    (
                        &overlay,
                        ColorTransitionKind::Apply,
                        ColorProgramScope { epoch: 3, ..o }
                    )
                ]
            )
            .is_err()
        );
        let (foreign, f) =
            transition_for(Arc::new(()), 66, AtomicPlaneRole::Overlay, 71, io.clone());
        assert!(
            inv.append_bundle_many(
                &session,
                &base,
                &[both[0], (&foreign, ColorTransitionKind::Apply, f)]
            )
            .is_err()
        );
        let (collision, c) = transition_for(session.clone(), 66, AtomicPlaneRole::Overlay, 70, io);
        assert!(
            inv.append_bundle_many(
                &session,
                &base,
                &[both[0], (&collision, ColorTransitionKind::Apply, c)]
            )
            .is_err()
        );
        let mut detached = AtomicRequest::new();
        detached
            .set_overlay_plane(o.plane, PlanePropertyId(id(2)), 0)
            .unwrap();
        assert!(
            inv.append_bundle_many(&session, &detached, &[both[1]])
                .is_err()
        );
        assert_eq!(base.assignment_count(), 3);
        let restored = inv
            .append_bundle_many(
                &session,
                &base,
                &[
                    (&primary, ColorTransitionKind::Restore, p),
                    (&overlay, ColorTransitionKind::Restore, o),
                ],
            )
            .unwrap();
        assert_eq!(
            restored,
            inv.append_bundle::<FakeIo>(&session, &base, None).unwrap()
        );
    }

    #[test]
    fn color_session_full_bundle_is_explicit_and_immutable() {
        let inventory = inventory();
        let session = Arc::new(());
        let (transition, scope) = transition(session.clone());
        let base = bundle();
        let request = inventory
            .append_bundle(
                &session,
                &base,
                Some((&transition, ColorTransitionKind::Apply, scope)),
            )
            .unwrap();
        let again = inventory
            .append_bundle(
                &session,
                &base,
                Some((&transition, ColorTransitionKind::Apply, scope)),
            )
            .unwrap();
        assert_eq!(request, again);
        assert_eq!(base.assignment_count(), 3);
        assert!(request.touches_object_kind(DrmObjectKind::ColorOp));
        assert_eq!(request.assignment_count(), 7);
        assert!(
            request
                .plane_writes()
                .any(|(plane, _, prop, value)| plane.get() == 65 && prop == 4 && value == 70)
        );
        assert!(
            request
                .plane_writes()
                .any(|(plane, _, prop, value)| plane.get() == 66 && prop == 4 && value == 0)
        );
        assert_eq!(
            request
                .plane_writes()
                .filter(|(plane, _, _, _)| plane.get() == 67)
                .count(),
            1
        );
        let restored = inventory
            .append_bundle(
                &session,
                &base,
                Some((&transition, ColorTransitionKind::Restore, scope)),
            )
            .unwrap();
        let identity = inventory
            .append_bundle::<FakeIo>(&session, &base, None)
            .unwrap();
        assert_eq!(restored, identity);
        assert_eq!(identity.assignment_count(), 5);
        assert!(!identity.touches_object_kind(DrmObjectKind::ColorOp));
        assert!(
            inventory
                .append_bundle(
                    &Arc::new(()),
                    &base,
                    Some((&transition, ColorTransitionKind::Apply, scope))
                )
                .is_err()
        );
        assert!(
            inventory
                .append_bundle(
                    &session,
                    &AtomicRequest::new(),
                    Some((&transition, ColorTransitionKind::Apply, scope))
                )
                .is_err()
        );
        let submission = AtomicSubmission::test_only(request);
        assert!(submission.flags.contains_test_only());
        assert_eq!(submission.user_data, 0);
    }
    #[test]
    fn color_session_rejects_unrestorable_or_incompatible_state() {
        let session = Arc::new(());
        let base = bundle();
        let inv = ColorSessionInventory::discover_with(&[65], |_| Ok(props(1, Some(70)))).unwrap();
        assert!(!inv.identity_baseline());
        assert!(inv.append_bundle::<FakeIo>(&session, &base, None).is_err());
        assert!(
            ColorSessionInventory::discover_with(&[65, 65], |_| Ok(props(1, Some(0)))).is_err()
        );
        assert!(ColorSessionInventory::discover_with(&[65], |_| Ok(props(1, None))).is_err());
        let inv = inventory();
        for prop in [4, 5, 999] {
            let mut bad = base.clone();
            bad.set_plane(PlaneId::new(65).unwrap(), PlanePropertyId(id(prop)), 0)
                .unwrap();
            assert!(inv.append_bundle::<FakeIo>(&session, &bad, None).is_err());
        }
        let mut bad = base.clone();
        bad.set_overlay_plane(PlaneId::new(65).unwrap(), PlanePropertyId(id(3)), 42)
            .unwrap();
        assert!(inv.append_bundle::<FakeIo>(&session, &bad, None).is_err());
    }
    #[test]
    fn color_session_owned_transport_keeps_real_blobs_alive_across_threads() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<OwnedColorTransition>();
        send_sync::<OwnedModernColorSession>();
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
        let session = OwnedModernColorSession::discover(file.into()).unwrap();
        let inv = session.discover_pipeline(plane).unwrap();
        let entry = session
            .inventory
            .planes()
            .iter()
            .find(|p| p.plane == plane)
            .unwrap();
        let scope = ColorProgramScope {
            output: OutputId::from_raw(1).unwrap(),
            epoch: 1,
            crtc: 42,
            plane,
            role: entry.role,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 0,
        };
        let mut cache = session.cache();
        let a = cache
            .get_or_prepare(
                scope,
                ColorProgram::compile(&inv, &[ColorTransformOp::Matrix3x4([0.5; 12])]).unwrap(),
            )
            .unwrap();
        let b = cache
            .get_or_prepare(scope, ColorProgram::compile(&inv, &[]).unwrap())
            .unwrap();
        let transition = OwnedColorTransition::new(a, b).unwrap();
        let base = AtomicRequest::primary_flip(
            plane,
            PlanePropertyId(entry.framebuffer),
            FramebufferId::new(1).unwrap(),
        )
        .unwrap();
        drop(cache);
        std::thread::spawn(move || {
            let a = session
                .prepare(&base, &transition, ColorTransitionKind::Apply, scope)
                .unwrap();
            let b = session
                .prepare(&base, &transition, ColorTransitionKind::Apply, scope)
                .unwrap();
            assert_eq!(a, b);
            let restore = session
                .prepare(&base, &transition, ColorTransitionKind::Restore, scope)
                .unwrap();
            assert_eq!(restore.assignment_count(), 2);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn color_session_real_inventory_and_bundle_preparation() {
        use std::os::fd::AsFd;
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
        let session = ModernColorSession::discover(file.as_fd()).unwrap();
        let inv = session.discover_pipeline(plane).unwrap();
        let entry = session
            .inventory()
            .planes()
            .iter()
            .find(|p| p.plane == plane)
            .unwrap();
        let mut cache = session.cache();
        let scope = ColorProgramScope {
            output: OutputId::from_raw(1).unwrap(),
            epoch: 1,
            crtc: 42,
            plane,
            role: entry.role,
            fourcc: u32::from_le_bytes(*b"XR24"),
            modifier: 0,
            revision: 0,
        };
        let a = cache
            .get_or_prepare(
                scope,
                ColorProgram::compile(
                    &inv,
                    &[ColorTransformOp::Matrix3x4([
                        0.8, 0., 0., 0., 0., 0.8, 0., 0., 0., 0., 0.8, 0.,
                    ])],
                )
                .unwrap(),
            )
            .unwrap();
        let b = cache
            .get_or_prepare(scope, ColorProgram::compile(&inv, &[]).unwrap())
            .unwrap();
        let transition = ColorTransition::new(a, b).unwrap();
        // Deliberately synthetic FB ID, inspect only. Never submit.
        let base = AtomicRequest::primary_flip(
            plane,
            PlanePropertyId(entry.framebuffer),
            FramebufferId::new(1).unwrap(),
        )
        .unwrap();
        let prepared = session
            .prepare(
                &base,
                Some((&transition, ColorTransitionKind::Apply, scope)),
            )
            .unwrap();
        let restore = session
            .prepare(
                &base,
                Some((&transition, ColorTransitionKind::Restore, scope)),
            )
            .unwrap();
        assert!(
            prepared
                .inspect()
                .touches_object_kind(DrmObjectKind::ColorOp)
        );
        assert_eq!(restore.inspect().assignment_count(), 2);
        eprintln!(
            "{} planes, {} modern selectors, all bypass; prepared apply and restore; no TEST_ONLY or commit",
            session.inventory().planes().len(),
            session
                .inventory()
                .planes()
                .iter()
                .filter(|p| p.selector.is_some())
                .count()
        );
    }
}
