//! Read-only colorop inventory and ordered, exact-operation planning.
//! A plan describes capabilities, not pixel equivalence or KMS validation.
//! Never enable the color-pipeline client capability on a live session FD.
use super::{AtomicKmsError, AtomicKmsErrorKind, DrmProperty, PlaneId, PropertyId};
use std::os::fd::AsFd;

const MAX_PIPELINES: usize = 16;
pub(super) const MAX_OPS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorOpKind {
    Curve {
        property: PropertyId,
        choices: Vec<super::DrmPropertyEnum>,
    },
    Lut1d {
        data: PropertyId,
        size: u32,
        interpolation: u64,
    },
    Matrix3x4 {
        data: PropertyId,
    },
    Multiplier {
        property: PropertyId,
    },
    Lut3d {
        data: PropertyId,
        size: u32,
        interpolation: u64,
    },
    Unknown(u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorOp {
    pub id: u32,
    pub bypass: Option<PropertyId>,
    pub kind: ColorOpKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorPipeline {
    pub root: u32,
    pub name: String,
    pub ops: Vec<ColorOp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaneColorPipelines {
    pub plane: PlaneId,
    pub selector: PropertyId,
    pub pipelines: Vec<ColorPipeline>,
    /// Broken chains are isolated; never use a partial chain.
    pub rejected_roots: Vec<u64>,
}

/// Exact operation requirements supplied by a future color transform compiler.
/// Sizes/interpolation are explicit; no approximate LUT substitution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorRequirement<'a> {
    Curve(&'a str),
    Lut1d { size: u32, interpolation: u64 },
    Matrix3x4,
    Multiplier,
    Lut3d { size: u32, interpolation: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorOpUse {
    Bypass,
    Active {
        requirement: usize,
        property: PropertyId,
        enum_value: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorPipelinePlan {
    pub plane: PlaneId,
    pub selector: PropertyId,
    /// Zero means bypass the complete pipeline.
    pub root: u32,
    pub operations: Vec<(u32, ColorOpUse)>,
}

fn malformed(message: &'static str) -> AtomicKmsError {
    AtomicKmsError::new(AtomicKmsErrorKind::MalformedPropertyBlob, message)
}

fn property<'a>(props: &'a [DrmProperty], name: &str) -> Option<&'a DrmProperty> {
    props.iter().find(|p| p.name() == name)
}

fn parse_op(id: u32, props: &[DrmProperty]) -> Result<(ColorOp, u32), AtomicKmsError> {
    // Duplicate metadata is ambiguous even if the names look familiar.
    for (i, p) in props.iter().enumerate() {
        if props[..i]
            .iter()
            .any(|other| other.name() == p.name() || other.id() == p.id())
        {
            return Err(malformed("duplicate colorop property"));
        }
    }
    let required =
        |name| property(props, name).ok_or_else(|| malformed("missing colorop property"));
    let kind = required("TYPE")?.value;
    let next =
        u32::try_from(required("NEXT")?.value).map_err(|_| malformed("invalid colorop NEXT"))?;
    let bypass = property(props, "BYPASS")
        .filter(|p| p.values.as_slice() == [0, 1])
        .map(DrmProperty::id);
    let data = || required("DATA").map(DrmProperty::id);
    let size = || {
        u32::try_from(required("SIZE")?.value)
            .ok()
            .filter(|n| *n >= 2)
            .ok_or_else(|| malformed("invalid colorop LUT size"))
    };
    let kind = match kind {
        x if x == u64::from(drm_sys::DRM_COLOROP_1D_CURVE) => {
            let curve = required("CURVE_1D_TYPE")?;
            if curve.enums.is_empty() {
                return Err(malformed("empty curve enum"));
            }
            ColorOpKind::Curve {
                property: curve.id(),
                choices: curve.enums.clone(),
            }
        }
        x if x == u64::from(drm_sys::DRM_COLOROP_1D_LUT) => ColorOpKind::Lut1d {
            data: data()?,
            size: size()?,
            interpolation: required("LUT1D_INTERPOLATION")?.value,
        },
        x if x == u64::from(drm_sys::DRM_COLOROP_CTM_3X4) => {
            ColorOpKind::Matrix3x4 { data: data()? }
        }
        x if x == u64::from(drm_sys::DRM_COLOROP_MULTIPLIER) => ColorOpKind::Multiplier {
            property: required("MULTIPLIER")?.id(),
        },
        x if x == u64::from(drm_sys::DRM_COLOROP_3D_LUT) => ColorOpKind::Lut3d {
            data: data()?,
            size: size()?,
            interpolation: required("LUT3D_INTERPOLATION")?.value,
        },
        _ => ColorOpKind::Unknown(kind),
    };
    Ok((ColorOp { id, bypass, kind }, next))
}

impl PlaneColorPipelines {
    /// Discover using object IDs, never vendor pipeline names. Bounded
    /// traversal rejects cycles, invalid roots and truncated chains.
    pub fn discover_with(
        plane: PlaneId,
        properties: &[DrmProperty],
        mut query: impl FnMut(u32) -> Result<Vec<DrmProperty>, AtomicKmsError>,
    ) -> Result<Self, AtomicKmsError> {
        let selector = property(properties, "COLOR_PIPELINE").ok_or_else(|| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                "plane lacks COLOR_PIPELINE",
            )
        })?;
        if selector.enums.len() > MAX_PIPELINES + 1 || !selector.enums.iter().any(|e| e.value == 0)
        {
            return Err(malformed("invalid COLOR_PIPELINE enum"));
        }
        let mut result = Self {
            plane,
            selector: selector.id(),
            pipelines: Vec::new(),
            rejected_roots: Vec::new(),
        };
        for root in &selector.enums {
            if root.value == 0 {
                continue;
            }
            if selector
                .enums
                .iter()
                .filter(|e| e.value == root.value)
                .count()
                != 1
            {
                if !result.rejected_roots.contains(&root.value) {
                    result.rejected_roots.push(root.value);
                }
                continue;
            }
            let chain = (|| {
                let mut next =
                    u32::try_from(root.value).map_err(|_| malformed("invalid pipeline root"))?;
                let mut ops = Vec::<ColorOp>::new();
                while next != 0 {
                    if ops.len() == MAX_OPS || ops.iter().any(|op| op.id == next) {
                        return Err(malformed("cyclic or oversized colorop chain"));
                    }
                    let (op, following) = parse_op(next, &query(next)?)?;
                    ops.push(op);
                    next = following;
                }
                Ok::<_, AtomicKmsError>(ColorPipeline {
                    root: root.value as u32,
                    name: root.name.clone(),
                    ops,
                })
            })();
            match chain {
                Ok(chain) => result.pipelines.push(chain),
                Err(_) => result.rejected_roots.push(root.value),
            }
        }
        Ok(result)
    }

    /// Probe exactly the selected primary on a fresh file description.
    /// Compare the actual open character-device identity before changing
    /// its client capabilities. Never dup or mutate the production FD.
    /// No master acquisition request, blob creation or display commit.
    pub fn probe_for_live_device(
        live: &std::fs::File,
        device: &std::path::Path,
        plane: PlaneId,
    ) -> Result<Self, AtomicKmsError> {
        Self::with_live_device_probe(live, device, plane, |probe| {
            Self::discover_on_enabled_fd(probe.as_fd(), plane)
        })
    }

    /// Same isolated descriptor check as discovery, with an inherited
    /// identity TEST_ONLY. The result is diagnostic; never authorizes
    /// activating the production FD.
    pub fn qualify_for_live_device(
        live: &std::fs::File,
        device: &std::path::Path,
        plane: PlaneId,
        connector: super::ConnectorId,
        crtc: super::CrtcId,
        format: u32,
        output: crate::core::OutputId,
    ) -> Result<(), AtomicKmsError> {
        Self::with_live_device_probe(live, device, plane, |probe| {
            let lifecycle = super::color_lifecycle::ModernColorLifecycle::discover(
                probe.into(),
                connector,
                crtc,
                format,
                output,
            )?;
            if lifecycle.discover_pipeline()?.plane != plane {
                return Err(malformed("isolated qualification selected another primary"));
            }
            lifecycle.qualify_inherited_identity()
        })
    }

    fn with_live_device_probe<T>(
        live: &std::fs::File,
        device: &std::path::Path,
        plane: PlaneId,
        operation: impl FnOnce(std::fs::File) -> Result<T, AtomicKmsError>,
    ) -> Result<T, AtomicKmsError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let metadata = |file: &std::fs::File| {
            file.metadata().map_err(|e| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::Io,
                    format!("color probe device metadata: {e}"),
                )
            })
        };
        let active = metadata(live)?;
        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(device)
            .map_err(|e| {
                AtomicKmsError::new(
                    AtomicKmsErrorKind::Io,
                    format!("open isolated color probe: {e}"),
                )
            })?;
        let candidate = metadata(&probe)?;
        if !active.file_type().is_char_device()
            || !candidate.file_type().is_char_device()
            || active.rdev() != candidate.rdev()
        {
            return Err(malformed("color probe does not match live DRM device"));
        }
        let live_before =
            super::object_properties(live.as_fd(), plane.get(), drm_sys::DRM_MODE_OBJECT_PLANE)?;
        if property(&live_before, "COLOR_PIPELINE").is_some() {
            return Err(malformed(
                "live DRM session already uses modern plane color",
            ));
        }
        Self::enable_probe_caps(probe.as_fd())?;
        let result = operation(probe);
        // Check visibility, not mutable property values: another authorized
        // presentation may legitimately change FB_ID during a probe.
        let live_after =
            super::object_properties(live.as_fd(), plane.get(), drm_sys::DRM_MODE_OBJECT_PLANE)?;
        if property(&live_after, "COLOR_PIPELINE").is_some()
            || ["COLOR_ENCODING", "COLOR_RANGE"].iter().any(|name| {
                property(&live_before, name).map(DrmProperty::id)
                    != property(&live_after, name).map(DrmProperty::id)
            })
        {
            return Err(malformed(
                "live plane color API changed during isolated probe",
            ));
        }
        result
    }

    /// Terminal diagnostic on a newly opened, unpublished startup
    /// descriptor. The caller MUST dispose of the whole file description
    /// after this call, even on failure; never use it for legacy KMS.
    /// No real display commit and no acquisition of DRM master here.
    pub fn qualify_on_disposable_startup_fd(
        fd: std::os::fd::OwnedFd,
        connector: super::ConnectorId,
        crtc: super::CrtcId,
        format: u32,
        output: crate::core::OutputId,
    ) -> Result<(), AtomicKmsError> {
        Self::enable_probe_caps(fd.as_fd())?;
        let lifecycle = super::color_lifecycle::ModernColorLifecycle::discover(
            fd, connector, crtc, format, output,
        )?;
        lifecycle.qualify_inherited_identity()
    }

    /// A fresh file description is required: dup() would share the live
    /// client's capabilities. The FD is opened here and never exported.
    /// Only capability/property ioctls; no master, modeset or atomic commit.
    pub fn probe(device: &std::path::Path, plane: PlaneId) -> Result<Self, AtomicKmsError> {
        let file = Self::open_probe_file(device)?;
        Self::discover_on_enabled_fd(file.as_fd(), plane)
    }

    pub(super) fn open_probe_file(
        device: &std::path::Path,
    ) -> Result<std::fs::File, AtomicKmsError> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(device)
            .map_err(|e| {
                AtomicKmsError::new(AtomicKmsErrorKind::Io, format!("open color probe: {e}"))
            })?;
        Self::enable_probe_caps(file.as_fd())?;
        Ok(file)
    }

    fn enable_probe_caps(fd: std::os::fd::BorrowedFd<'_>) -> Result<(), AtomicKmsError> {
        super::enable_atomic_client_capability(fd)?;
        drm_ffi::set_capability(
            fd,
            u64::from(drm_sys::DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE),
            true,
        )
        .map_err(|e| {
            AtomicKmsError::new(
                AtomicKmsErrorKind::Unsupported,
                format!("enable color probe capability: {e}"),
            )
        })?;
        Ok(())
    }

    /// Read only; capabilities must already be configured on this FD.
    pub fn discover_on_enabled_fd(
        fd: std::os::fd::BorrowedFd<'_>,
        plane: PlaneId,
    ) -> Result<Self, AtomicKmsError> {
        let properties = super::object_properties(fd, plane.get(), drm_sys::DRM_MODE_OBJECT_PLANE)?;
        Self::discover_with(plane, &properties, |id| {
            super::object_properties(fd, id, drm_sys::DRM_MODE_OBJECT_COLOROP)
        })
    }

    /// Find an ordered exact match. DP handles optional operations before
    /// mandatory ones without greedily consuming a requirement too early.
    /// Prefer fewer blocks, then lower root ID for deterministic selection.
    pub fn select(&self, requirements: &[ColorRequirement<'_>]) -> Option<ColorPipelinePlan> {
        if requirements.is_empty() {
            return Some(ColorPipelinePlan {
                plane: self.plane,
                selector: self.selector,
                root: 0,
                operations: Vec::new(),
            });
        }
        if requirements.len() > MAX_OPS {
            return None;
        }
        self.pipelines
            .iter()
            .filter_map(|chain| {
                let operations = chain.plan(requirements)?;
                Some(ColorPipelinePlan {
                    plane: self.plane,
                    selector: self.selector,
                    root: chain.root,
                    operations,
                })
            })
            .min_by_key(|plan| (plan.operations.len(), plan.root))
    }
}

impl ColorOpKind {
    fn assignment(&self, requirement: ColorRequirement<'_>, index: usize) -> Option<ColorOpUse> {
        use ColorRequirement as R;
        let (property, enum_value) = match (self, requirement) {
            (Self::Curve { property, choices }, R::Curve(name)) => {
                let mut matches = choices.iter().filter(|e| e.name == name);
                let value = matches.next()?.value;
                if matches.next().is_some() {
                    return None;
                }
                (*property, Some(value))
            }
            (Self::Matrix3x4 { data }, R::Matrix3x4) => (*data, None),
            (Self::Multiplier { property }, R::Multiplier) => (*property, None),
            (
                Self::Lut1d {
                    data,
                    size,
                    interpolation,
                },
                R::Lut1d {
                    size: n,
                    interpolation: i,
                },
            )
            | (
                Self::Lut3d {
                    data,
                    size,
                    interpolation,
                },
                R::Lut3d {
                    size: n,
                    interpolation: i,
                },
            ) if *size == n && *interpolation == i => (*data, None),
            _ => return None,
        };
        Some(ColorOpUse::Active {
            requirement: index,
            property,
            enum_value,
        })
    }
}

impl ColorPipeline {
    fn plan(&self, requirements: &[ColorRequirement<'_>]) -> Option<Vec<(u32, ColorOpUse)>> {
        if self.ops.len() > MAX_OPS {
            return None;
        }
        let n = self.ops.len();
        let m = requirements.len();
        let mut reachable = [[false; MAX_OPS + 1]; MAX_OPS + 1];
        reachable[n][m] = true;
        for i in (0..n).rev() {
            for j in (0..=m).rev() {
                reachable[i][j] = (self.ops[i].bypass.is_some() && reachable[i + 1][j])
                    || (j < m
                        && reachable[i + 1][j + 1]
                        && self.ops[i].kind.assignment(requirements[j], j).is_some());
            }
        }
        if !reachable[0][0] {
            return None;
        }
        let mut j = 0;
        let mut operations = Vec::with_capacity(n);
        for (i, op) in self.ops.iter().enumerate() {
            let use_op = if j < m && reachable[i + 1][j + 1] {
                op.kind.assignment(requirements[j], j)
            } else {
                None
            };
            let selected = if let Some(active) = use_op {
                j += 1;
                active
            } else {
                ColorOpUse::Bypass
            };
            operations.push((op.id, selected));
        }
        Some(operations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::kms::DrmPropertyEnum;
    fn prop(id: u32, name: &str, value: u64) -> DrmProperty {
        DrmProperty::new(PropertyId::new(id).unwrap(), name, value)
    }
    fn choices(id: u32, name: &str, values: &[(u64, &str)]) -> DrmProperty {
        DrmProperty::with_metadata(
            PropertyId::new(id).unwrap(),
            name,
            0,
            vec![],
            values
                .iter()
                .map(|&(value, name)| DrmPropertyEnum {
                    value,
                    name: name.into(),
                })
                .collect(),
        )
    }
    fn op(kind: u64, next: u32, bypass: bool) -> Vec<DrmProperty> {
        let mut props = vec![prop(1, "TYPE", kind), prop(2, "NEXT", u64::from(next))];
        if bypass {
            props.push(DrmProperty::with_metadata(
                PropertyId::new(3).unwrap(),
                "BYPASS",
                0,
                vec![0, 1],
                vec![],
            ));
        }
        match kind {
            0 => props.push(choices(
                4,
                "CURVE_1D_TYPE",
                &[(42, "sRGB EOTF"), (17, "PQ EOTF")],
            )),
            1 => props.extend([
                prop(4, "DATA", 0),
                prop(5, "SIZE", 1024),
                prop(6, "LUT1D_INTERPOLATION", 0),
            ]),
            2 => props.push(prop(4, "DATA", 0)),
            3 => props.push(prop(4, "MULTIPLIER", 0)),
            4 => props.extend([
                prop(4, "DATA", 0),
                prop(5, "SIZE", 17),
                prop(6, "LUT3D_INTERPOLATION", 0),
            ]),
            _ => {}
        }
        props
    }
    fn discover(
        roots: &[(u64, &str)],
        query: impl FnMut(u32) -> Result<Vec<DrmProperty>, AtomicKmsError>,
    ) -> PlaneColorPipelines {
        PlaneColorPipelines::discover_with(
            PlaneId::new(65).unwrap(),
            &[choices(9, "COLOR_PIPELINE", roots)],
            query,
        )
        .unwrap()
    }
    #[test]
    fn color_pipeline_discovery_is_bounded_and_isolates_invalid_chains() {
        let inventory = discover(
            &[
                (0, "Bypass"),
                (10, "Vendor A"),
                (20, "Cycle"),
                (30, "Unknown"),
                (40, "Too long"),
                (50, "Missing"),
                (u64::MAX, "Invalid"),
                (60, "Duplicate"),
                (60, "Duplicate2"),
            ],
            |id| match id {
                10 => Ok(op(0, 11, true)),
                11 => Ok(op(2, 12, true)),
                12 => Ok(op(1, 0, true)),
                20 => Ok(op(0, 21, true)),
                21 => Ok(op(2, 20, true)),
                30 => Ok(op(99, 0, false)),
                40 => Ok(op(2, 100, true)),
                100..=140 => Ok(op(2, id + 1, true)),
                _ => Err(malformed("missing object")),
            },
        );
        assert_eq!(
            inventory
                .pipelines
                .iter()
                .map(|p| p.root)
                .collect::<Vec<_>>(),
            vec![10, 30]
        );
        assert_eq!(inventory.rejected_roots, vec![20, 40, 50, u64::MAX, 60]);
        assert_eq!(inventory.select(&[]).unwrap().root, 0);
        let plan = inventory
            .select(&[
                ColorRequirement::Curve("sRGB EOTF"),
                ColorRequirement::Matrix3x4,
                ColorRequirement::Lut1d {
                    size: 1024,
                    interpolation: 0,
                },
            ])
            .unwrap();
        assert_eq!(plan.root, 10);
        assert_eq!(
            plan.operations[0].1,
            ColorOpUse::Active {
                requirement: 0,
                property: PropertyId::new(4).unwrap(),
                enum_value: Some(42)
            }
        );
        assert!(
            inventory
                .select(&[ColorRequirement::Lut1d {
                    size: 512,
                    interpolation: 0
                }])
                .is_none()
        );
        assert!(
            inventory
                .select(&[ColorRequirement::Lut1d {
                    size: 1024,
                    interpolation: 1
                }])
                .is_none()
        );
        assert!(
            inventory
                .select(&[
                    ColorRequirement::Matrix3x4,
                    ColorRequirement::Curve("sRGB EOTF")
                ])
                .is_none()
        );
    }
    #[test]
    fn color_pipeline_planner_handles_mandatory_stages_and_unknown_bypass() {
        let inventory = discover(
            &[
                (0, "Bypass"),
                (10, "Optional then mandatory"),
                (20, "Shorter"),
            ],
            |id| {
                Ok(match id {
                    10 => op(2, 11, true),
                    11 => op(99, 12, true),
                    12 => op(2, 13, false),
                    13 => op(3, 0, true),
                    20 => op(2, 21, false),
                    21 => op(4, 0, false),
                    _ => unreachable!(),
                })
            },
        );
        let plan = inventory.select(&[ColorRequirement::Matrix3x4]).unwrap();
        assert_eq!(plan.root, 10);
        assert_eq!(
            plan.operations.iter().map(|p| p.1).collect::<Vec<_>>(),
            vec![
                ColorOpUse::Bypass,
                ColorOpUse::Bypass,
                ColorOpUse::Active {
                    requirement: 0,
                    property: PropertyId::new(4).unwrap(),
                    enum_value: None
                },
                ColorOpUse::Bypass
            ]
        );
        let shorter = inventory
            .select(&[
                ColorRequirement::Matrix3x4,
                ColorRequirement::Lut3d {
                    size: 17,
                    interpolation: 0,
                },
            ])
            .unwrap();
        assert_eq!(shorter.root, 20);
        assert!(inventory.select(&[ColorRequirement::Multiplier]).is_none());
    }
    #[test]
    fn color_pipeline_startup_probe_preserves_live_legacy_capabilities() {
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
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        super::super::enable_atomic_client_capability(file.as_fd()).unwrap();
        let result =
            PlaneColorPipelines::probe_for_live_device(&file, std::path::Path::new(&path), plane)
                .unwrap();
        assert!(!result.pipelines.is_empty());
        if std::env::var_os("TYPHON_TEST_COLOR_QUALIFY").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            let connector = super::super::ConnectorId::new(
                std::env::var("TYPHON_TEST_COLOR_CONNECTOR")
                    .unwrap()
                    .parse()
                    .unwrap(),
            )
            .unwrap();
            let crtc = super::super::CrtcId::new(
                std::env::var("TYPHON_TEST_COLOR_CRTC")
                    .unwrap()
                    .parse()
                    .unwrap(),
            )
            .unwrap();
            match PlaneColorPipelines::qualify_for_live_device(
                &file,
                std::path::Path::new(&path),
                plane,
                connector,
                crtc,
                u32::from_le_bytes(*b"XR24"),
                crate::core::OutputId::from_raw(1).unwrap(),
            ) {
                Ok(()) => eprintln!("isolated startup identity TEST_ONLY accepted; no real commit"),
                Err(error) if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EPERM)) => {
                    eprintln!("isolated startup identity TEST_ONLY denied by DRM master: {error}")
                }
                Err(error) => panic!("unexpected qualification error: {error}"),
            }
        }

        assert!(
            property(
                &super::super::object_properties(
                    file.as_fd(),
                    plane.get(),
                    drm_sys::DRM_MODE_OBJECT_PLANE
                )
                .unwrap(),
                "COLOR_PIPELINE"
            )
            .is_none()
        );
        assert!(
            PlaneColorPipelines::probe_for_live_device(
                &file,
                std::path::Path::new("/dev/null"),
                plane
            )
            .is_err()
        );
        eprintln!(
            "isolated startup color probe: {} chains, unchanged legacy client visibility",
            result.pipelines.len()
        );
    }

    #[test]
    fn color_pipeline_hardware_probe_on_separate_fd() {
        let Some(path) = std::env::var_os("TYPHON_TEST_COLOR_DEVICE") else {
            return;
        };
        let plane = std::env::var("TYPHON_TEST_COLOR_PLANE")
            .unwrap()
            .parse::<u32>()
            .unwrap();
        let result =
            PlaneColorPipelines::probe(std::path::Path::new(&path), PlaneId::new(plane).unwrap())
                .unwrap();
        eprintln!(
            "plane {plane}: {} chains, rejected {:?}; {:?}",
            result.pipelines.len(),
            result.rejected_roots,
            result
                .pipelines
                .iter()
                .map(|p| (&p.name, p.root, p.ops.len()))
                .collect::<Vec<_>>()
        );
        assert!(!result.pipelines.is_empty());
        assert!(result.rejected_roots.is_empty());
        let plan = result.select(&[ColorRequirement::Matrix3x4]).unwrap();
        eprintln!("matrix-only capability plan: {plan:?}");
        assert_eq!(
            plan.operations
                .iter()
                .filter(|(_, op)| matches!(op, ColorOpUse::Active { .. }))
                .count(),
            1
        );
    }
}
