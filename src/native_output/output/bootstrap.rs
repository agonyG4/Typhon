use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeOutputBootstrap {
    pub(crate) runtime_dir: Option<PathBuf>,
    pub(crate) kms_device: Option<PathBuf>,
    pub(crate) render_device: Option<PathBuf>,
    pub(crate) kms_resources: Result<Option<KmsResources>, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeConnector {
    pub(crate) name: String,
    pub(crate) connector_id: Option<u32>,
    pub(crate) vrr_capable: Option<bool>,
    pub(crate) edid_vrr_range: Option<EdidVrrRange>,
}

/// Startup VRR policy: `OBLIVION_ONE_VRR` when set, else the policy saved by
/// `display.vrr.set`, else Auto. Never fails; a bad file means Auto.
pub(crate) fn native_vrr_policy_at_startup()
-> (VrrPolicy, oblivion_one::display_vrr::VrrPolicySource) {
    oblivion_one::display_vrr::select_startup_vrr_policy(
        native_vrr_policy_from_environment(),
        &oblivion_one::display_vrr::DisplayVrrStore::from_environment(),
    )
}

fn native_vrr_policy_from_environment() -> Option<VrrPolicy> {
    let value = std::env::var_os(oblivion_one::display_vrr::VRR_ENVIRONMENT_VARIABLE)?;
    let value = value.to_string_lossy();
    let policy = VrrPolicy::from_environment(Some(&value));
    if should_warn_unknown_vrr_policy(&value, policy) {
        eprintln!("native KMS: unknown OBLIVION_ONE_VRR={value:?}; using auto");
    }
    Some(policy)
}

fn should_warn_unknown_vrr_policy(value: &str, policy: VrrPolicy) -> bool {
    policy == VrrPolicy::Auto && !value.trim().eq_ignore_ascii_case("auto")
}

pub(crate) const fn vrr_doctor_severity(
    requested: VrrPolicy,
    supported: bool,
) -> oblivion_one::control_snapshots::DoctorSeverity {
    match requested {
        VrrPolicy::On if !supported => oblivion_one::control_snapshots::DoctorSeverity::Warning,
        VrrPolicy::Auto | VrrPolicy::Off | VrrPolicy::On => {
            oblivion_one::control_snapshots::DoctorSeverity::Ok
        }
    }
}

#[cfg(test)]
mod doctor_tests {
    use super::*;
    use oblivion_one::control_snapshots::DoctorSeverity;

    #[test]
    fn doctor_severity_reports_only_hard_capability_unavailability_for_on() {
        for supported in [false, true] {
            assert_eq!(
                vrr_doctor_severity(VrrPolicy::Off, supported),
                DoctorSeverity::Ok
            );
            assert_eq!(
                vrr_doctor_severity(VrrPolicy::Auto, supported),
                DoctorSeverity::Ok
            );
        }
        assert_eq!(vrr_doctor_severity(VrrPolicy::On, true), DoctorSeverity::Ok);
        assert_eq!(
            vrr_doctor_severity(VrrPolicy::On, false),
            DoctorSeverity::Warning
        );
    }

    #[test]
    fn trimmed_auto_vrr_policy_is_not_diagnosed_as_unknown() {
        for value in ["auto", " AUTO ", " auto "] {
            let policy = VrrPolicy::from_environment(Some(value));
            assert_eq!(policy, VrrPolicy::Auto);
            assert!(!should_warn_unknown_vrr_policy(value, policy));
        }

        let policy = VrrPolicy::from_environment(Some(" automatic "));
        assert!(should_warn_unknown_vrr_policy(" automatic ", policy));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KmsResources {
    pub(crate) crtc_count: usize,
    pub(crate) connector_count: usize,
    pub(crate) encoder_count: usize,
    pub(crate) connected_connector_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeModePreference {
    Auto,
    Preferred,
    HighResolution,
    HighRefresh,
    Exact {
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeModeStartupSource {
    EnvironmentOverride,
    Persisted,
    NormalSelection,
}

pub(crate) fn native_mode_startup_source(
    environment_override: Option<NativeModePreference>,
    persisted_mode_resolved: bool,
) -> NativeModeStartupSource {
    if environment_override.is_some() {
        NativeModeStartupSource::EnvironmentOverride
    } else if persisted_mode_resolved {
        NativeModeStartupSource::Persisted
    } else {
        NativeModeStartupSource::NormalSelection
    }
}

impl NativeModePreference {
    pub(crate) fn from_env_override() -> Option<Self> {
        let Some(value) = std::env::var_os("OBLIVION_ONE_MODE") else {
            return None;
        };
        let value = value.to_string_lossy();
        let preference = Self::parse(&value);
        if preference == Self::Auto {
            if !value.eq_ignore_ascii_case("auto") {
                eprintln!("native KMS: unknown OBLIVION_ONE_MODE={value:?}; using auto");
            }
            return None;
        }
        Some(preference)
    }

    pub(crate) fn parse(value: &str) -> Self {
        let value = value.trim();
        if value.eq_ignore_ascii_case("auto") {
            return Self::Auto;
        }
        if value.eq_ignore_ascii_case("highres") {
            return Self::HighResolution;
        }
        if value.eq_ignore_ascii_case("preferred") {
            return Self::Preferred;
        }
        if value.eq_ignore_ascii_case("highrr") || value.eq_ignore_ascii_case("highrefresh") {
            return Self::HighRefresh;
        }
        Self::parse_exact(value).unwrap_or(Self::Auto)
    }

    pub(crate) fn parse_exact(value: &str) -> Option<Self> {
        let (resolution, refresh) = value.split_once('@').unwrap_or((value, ""));
        let (width, height) = resolution
            .split_once(['x', 'X'])
            .and_then(|(width, height)| {
                Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
            })?;
        let refresh_hz = if refresh.trim().is_empty() {
            None
        } else {
            Some(parse_refresh_hz(refresh.trim())?)
        };
        Some(Self::Exact {
            width,
            height,
            refresh_hz,
        })
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Preferred => "preferred",
            Self::HighResolution => "highres",
            Self::HighRefresh => "highrr",
            Self::Exact { .. } => "exact",
        }
    }
}

pub(crate) fn parse_refresh_hz(value: &str) -> Option<u32> {
    if let Ok(refresh) = value.parse::<u32>() {
        return Some(refresh);
    }
    let refresh = value.parse::<f64>().ok()?;
    if refresh.is_finite() && refresh > 0.0 {
        Some(refresh.round() as u32)
    } else {
        None
    }
}

/// Prefer a card with a physically connected sink; retain deterministic
/// ordering for ties and for machines that start with every monitor off.
/// Sysfs is only a hint: libseat and KMS still authorize the actual device.
pub(crate) fn connected_kms_card_at(sysfs: &Path, devices: &Path) -> Option<PathBuf> {
    let mut cards = fs::read_dir(sysfs).ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let (card, _) = name.to_str()?.split_once('-')?;
            let number = card.strip_prefix("card")?.parse::<u32>().ok()?;
            if fs::read_to_string(entry.path().join("status")).ok()?.trim() != "connected" {
                return None;
            }
            let path = devices.join(card);
            path.exists().then_some((number,path))
        }).collect::<Vec<_>>();
    cards.sort_by_key(|(number,_)|*number);
    cards.into_iter().next().map(|(_,path)|path)
}

#[cfg(test)]
mod startup_card_tests {
    use super::*;
    #[test]
    fn prefers_connected_existing_card_and_ignores_disconnected_lower_index() {
        let root=std::env::temp_dir().join(format!("typhon-card-test-{}",std::process::id()));
        fs::create_dir(&root).unwrap();
        let sysfs=root.join("sys");
        let devices=root.join("dev");
        fs::create_dir(&sysfs).unwrap();
        fs::create_dir(&devices).unwrap();
        for (connector,status) in [("card0-DP-1","disconnected"),("card1-HDMI-A-1","connected"),
            ("card2-DP-1","connected")] {
            let path=sysfs.join(connector);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("status"),status).unwrap();
        }
        fs::write(devices.join("card0"),"").unwrap();
        fs::write(devices.join("card2"),"").unwrap();
        assert_eq!(connected_kms_card_at(&sysfs,&devices),Some(devices.join("card2")));
        fs::write(devices.join("card1"),"").unwrap();
        assert_eq!(connected_kms_card_at(&sysfs,&devices),Some(devices.join("card1")));
        fs::write(sysfs.join("card1-HDMI-A-1/status"),"disconnected").unwrap();
        fs::write(sysfs.join("card2-DP-1/status"),"unknown").unwrap();
        assert_eq!(connected_kms_card_at(&sysfs,&devices),None);
        fs::remove_dir_all(root).unwrap();
    }
}

pub(crate) fn connected_kms_card() -> Option<PathBuf> {
    connected_kms_card_at(Path::new("/sys/class/drm"),Path::new("/dev/dri"))
}

impl NativeOutputBootstrap {
    pub(crate) fn discover() -> Self {
        let kms_device = connected_kms_card().or_else(|| first_dri_node("card"));
        let kms_resources = query_kms_resources(kms_device.as_deref());
        let render_device = kms_device
            .as_deref()
            .and_then(|path| {
                matching_render_node_for_card(
                    path,
                    Path::new("/sys/class/drm"),
                    Path::new("/dev/dri"),
                )
            })
            .or_else(|| first_dri_node("renderD"));
        Self {
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            kms_device,
            render_device,
            kms_resources,
        }
    }
}

pub(crate) fn matching_render_node_for_card(
    kms_device: &Path,
    drm_sysfs_root: &Path,
    dri_device_root: &Path,
) -> Option<PathBuf> {
    let card_name = kms_device.file_name()?.to_str()?;
    let drm_dir = drm_sysfs_root.join(card_name).join("device").join("drm");
    let mut render_nodes = fs::read_dir(drm_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            name.starts_with("renderD")
                .then(|| dri_device_root.join(name))
        })
        .collect::<Vec<_>>();
    render_nodes.sort();
    render_nodes.into_iter().next()
}
