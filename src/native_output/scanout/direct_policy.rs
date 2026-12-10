/// Product policy for attempting exact per-candidate Direct Scanout validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeDirectScanoutPreference {
    Off,
    Auto,
}

fn direct_scanout_deprecation_warning(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("experimental-auto") => {
            Some("OBLIVION_ONE_DIRECT_SCANOUT=experimental-auto is deprecated; use auto")
        }
        _ => None,
    }
}

impl Default for NativeDirectScanoutPreference {
    fn default() -> Self {
        Self::Auto
    }
}

impl NativeDirectScanoutPreference {
    pub(crate) fn from_env() -> Self {
        let value = std::env::var("OBLIVION_ONE_DIRECT_SCANOUT").ok();
        let preference = Self::from_value(value.as_deref());
        if let Some(warning) = direct_scanout_deprecation_warning(value.as_deref()) {
            eprintln!("native scanout: {warning}");
        } else if let Some(value) = value.as_deref()
            && value != "off"
            && value != "auto"
        {
            eprintln!("native scanout: unknown OBLIVION_ONE_DIRECT_SCANOUT={value:?}; using off");
        }
        eprintln!(
            "native scanout: direct_scanout_policy={}",
            preference.as_str()
        );
        preference
    }

    pub(crate) fn from_value(value: Option<&str>) -> Self {
        match value {
            None => Self::default(),
            Some("off") => Self::Off,
            Some("experimental-auto" | "auto") => Self::Auto,
            Some(_) => Self::Off,
        }
    }

    #[cfg(test)]
    pub(crate) fn parse(value: &str) -> Self {
        Self::from_value(Some(value))
    }

    pub(crate) const fn enabled(self) -> bool {
        matches!(self, Self::Auto)
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
        }
    }
}

pub(crate) fn direct_blocker(reason: &str) -> (&'static str, u64) {
    match reason {
        "acquire_not_ready" => ("acquire_not_ready", 1 << 0),
        "buffer_device_or_modifier_unproven" => ("buffer_device_or_modifier_unproven", 1 << 1),
        "atomic_backend_unavailable" => ("atomic_backend_unavailable", 1 << 2),
        "primary_in_fence_property_missing" => ("primary_in_fence_property_missing", 1 << 3),
        "candidate_plane_missing" => ("candidate_plane_missing", 1 << 4),
        "worker_unavailable" => ("worker_unavailable", 1 << 5),
        "import_failed" => ("import_failed", 1 << 6),
        "candidate_key_invalid" => ("candidate_key_invalid", 1 << 7),
        "test_only_rejected" => ("test_only_rejected", 1 << 8),
        "real_submit_rejected" => ("real_submit_rejected", 1 << 10),
        "primary_plane_format_modifier_unsupported" => {
            ("primary_plane_format_modifier_unsupported", 1 << 11)
        }
        "scanout_allocation_unproven" => ("scanout_allocation_unproven", 1 << 12),
        "scanout_allocation_pool_unstable" => ("scanout_allocation_pool_unstable", 1 << 47),
        "direct_no_change_reservation_unavailable" => {
            ("direct_no_change_reservation_unavailable", 1 << 48)
        }
        "presentation_test_only_rejected" => ("presentation_test_only_rejected", 1 << 13),
        "owner_missing" => ("owner_missing", 1 << 14),
        "owner_minimized" => ("owner_minimized", 1 << 15),
        "owner_does_not_cover_output" => ("owner_does_not_cover_output", 1 << 16),
        "owner_root_buffer_missing" => ("owner_root_buffer_missing", 1 << 17),
        "owner_tree_has_additional_surface" => ("owner_tree_has_additional_surface", 1 << 18),
        "owner_tree_content_above_source" => ("owner_tree_content_above_source", 1 << 19),
        "no_output_covering_application" => ("no_output_covering_application", 1 << 20),
        "effect_requires_composition" => ("effect_requires_composition", 1 << 21),
        "overlay_visible" => ("overlay_visible", 1 << 22),
        "fullscreen_underlay_visible" => ("fullscreen_underlay_visible", 1 << 23),
        "application_content_above" => ("application_content_above", 1 << 24),
        "server_side_decoration_visible" => ("server_side_decoration_visible", 1 << 25),
        "popup_visible" => ("popup_visible", 1 << 26),
        "non_dmabuf" => ("non_dmabuf", 1 << 27),
        "format_not_proven_opaque" => ("format_not_proven_opaque", 1 << 28),
        "buffer_size_mismatch" => ("buffer_size_mismatch", 1 << 29),
        "buffer_scale_unsupported" => ("buffer_scale_unsupported", 1 << 30),
        "buffer_transform_unsupported" => ("buffer_transform_unsupported", 1 << 31),
        "viewport_source_non_identity" => ("viewport_source_non_identity", 1 << 32),
        "viewport_destination_non_identity" => ("viewport_destination_non_identity", 1 << 33),
        "visual_clip_present" => ("visual_clip_present", 1 << 34),
        "presentation_clip" => ("presentation_clip", 1 << 35),
        "placement_mismatch" => ("placement_mismatch", 1 << 36),
        "resize_preview_active" => ("resize_preview_active", 1 << 37),
        "animation_transform" => ("animation_transform", 1 << 38),
        "presentation_opacity" => ("presentation_opacity", 1 << 39),
        "lifecycle_animation" => ("lifecycle_animation", 1 << 40),
        "window_exit_animation" => ("window_exit_animation", 1 << 41),
        "workspace_presentation_transition" => ("workspace_presentation_transition", 1 << 42),
        "workspace_overview" => ("workspace_overview", 1 << 43),
        "special_workspace_presentation_transition" => {
            ("special_workspace_presentation_transition", 1 << 44)
        }
        "special_workspace_dim" => ("special_workspace_dim", 1 << 45),
        "pending_or_unpublished_work" => ("pending_or_unpublished_work", 1 << 46),
        "primary_in_fence_payload_missing" => ("primary_in_fence_payload_missing", 1 << 49),
        "direct_qualified_reservation_unavailable" => ("direct_qualified_reservation_unavailable", 1 << 50),
        "direct_validation_cooldown" => ("direct_validation_cooldown", 1 << 51),
        "primary_in_fence_invalid" => ("primary_in_fence_invalid", 1 << 52),
        "primary_plane_rotation_unsupported" => ("primary_plane_rotation_unsupported", 1 << 53),
        "direct_color_state_unstable" => ("direct_color_state_unstable", 1 << 54),
        "color_requires_composition" => ("color_requires_composition", 1 << 55),
        _ => ("candidate_rejected", 1 << 9),
    }
}

/// Describes whether the runtime path can attempt direct presentation, not
/// whether any particular candidate has passed exact KMS validation.
pub(crate) fn direct_scanout_feature_state(
    policy_enabled: bool,
    scanout_destroyed: bool,
    direct_active: bool,
    explicit_atomic_scanout_available: bool,
    worker_transport_effective: bool,
    worker_exists: bool,
    worker_healthy: bool,
    session_active: bool,
) -> oblivion_one::control_snapshots::FeatureState {
    use oblivion_one::control_snapshots::FeatureState;

    if !policy_enabled || scanout_destroyed {
        FeatureState::Unavailable
    } else if direct_active {
        FeatureState::Active
    } else if explicit_atomic_scanout_available
        && worker_transport_effective
        && worker_exists
        && worker_healthy
        && session_active
    {
        FeatureState::Available
    } else {
        FeatureState::Configured
    }
}

pub(crate) fn direct_scanout_doctor_severity(
    enabled: bool,
    state: oblivion_one::control_snapshots::FeatureState,
) -> oblivion_one::control_snapshots::DoctorSeverity {
    use oblivion_one::control_snapshots::{DoctorSeverity, FeatureState};

    if !enabled {
        return DoctorSeverity::Ok;
    }
    match state {
        FeatureState::Configured => DoctorSeverity::Ok,
        FeatureState::Unavailable | FeatureState::Degraded => DoctorSeverity::Warning,
        FeatureState::Available | FeatureState::Active => DoctorSeverity::Ok,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_scanout_defaults_to_canonical_auto_and_unknown_values_stay_off() {
        assert_eq!(NativeDirectScanoutPreference::default().as_str(), "auto");
        assert_eq!(
            NativeDirectScanoutPreference::from_value(None).as_str(),
            "auto"
        );
        assert_eq!(
            NativeDirectScanoutPreference::from_value(Some("auto")).as_str(),
            "auto"
        );
        assert_eq!(
            NativeDirectScanoutPreference::parse("auto").as_str(),
            "auto"
        );
        assert_eq!(
            NativeDirectScanoutPreference::from_value(Some("experimental-auto")).as_str(),
            "auto"
        );
        assert_eq!(
            NativeDirectScanoutPreference::parse("experimental-auto").as_str(),
            "auto"
        );
        assert_eq!(
            NativeDirectScanoutPreference::from_value(Some("off")).as_str(),
            "off"
        );
        assert_eq!(
            NativeDirectScanoutPreference::from_value(Some("force")).as_str(),
            "off"
        );
        assert_eq!(
            NativeDirectScanoutPreference::from_value(Some("unknown")).as_str(),
            "off"
        );
        assert!(NativeDirectScanoutPreference::from_value(None).enabled());
        assert!(!NativeDirectScanoutPreference::from_value(Some("off")).enabled());
    }

    #[test]
    fn experimental_auto_warns_with_the_canonical_value_but_auto_does_not_warn() {
        assert_eq!(direct_scanout_deprecation_warning(Some("auto")), None);
        assert_eq!(
            direct_scanout_deprecation_warning(Some("experimental-auto")),
            Some("OBLIVION_ONE_DIRECT_SCANOUT=experimental-auto is deprecated; use auto")
        );
    }

    #[test]
    fn doctor_treats_auto_runtime_states_as_healthy() {
        use oblivion_one::control_snapshots::{DoctorSeverity, FeatureState};

        assert_eq!(
            direct_scanout_doctor_severity(false, FeatureState::Unavailable),
            DoctorSeverity::Ok
        );
        for state in [
            FeatureState::Configured,
            FeatureState::Available,
            FeatureState::Active,
        ] {
            assert_eq!(
                direct_scanout_doctor_severity(true, state),
                DoctorSeverity::Ok
            );
        }
        for state in [FeatureState::Unavailable, FeatureState::Degraded] {
            assert_eq!(
                direct_scanout_doctor_severity(true, state),
                DoctorSeverity::Warning
            );
        }
    }

    #[test]
    fn direct_scanout_feature_state_reports_operational_readiness() {
        use oblivion_one::control_snapshots::FeatureState;

        let state = |policy_enabled,
                     scanout_destroyed,
                     direct_active,
                     explicit_atomic_scanout_available,
                     worker_transport_effective,
                     worker_exists,
                     worker_healthy,
                     session_active| {
            direct_scanout_feature_state(
                policy_enabled,
                scanout_destroyed,
                direct_active,
                explicit_atomic_scanout_available,
                worker_transport_effective,
                worker_exists,
                worker_healthy,
                session_active,
            )
        };

        assert_eq!(
            state(false, false, false, true, true, true, true, true),
            FeatureState::Unavailable,
        );
        assert_eq!(
            state(true, true, false, true, true, true, true, true),
            FeatureState::Unavailable,
        );
        assert_eq!(
            state(true, false, true, false, false, false, false, false),
            FeatureState::Active,
        );
        assert_eq!(
            state(true, false, false, true, true, true, true, true),
            FeatureState::Available,
        );
        // Synchronous submission (including an auto startup fallback) is a
        // healthy composition fallback, but cannot attempt Direct Scanout.
        assert_eq!(
            state(true, false, false, true, false, false, false, true),
            FeatureState::Configured,
        );
        // A missing worker cannot make the path available.
        assert_eq!(
            state(true, false, false, true, true, false, false, true),
            FeatureState::Configured,
        );
        // A present but fatally failed worker has the same safe fallback state.
        assert_eq!(
            state(true, false, false, true, true, true, false, true),
            FeatureState::Configured,
        );
        assert_eq!(
            state(true, false, false, false, true, true, true, true),
            FeatureState::Configured,
        );
        assert_eq!(
            state(true, false, false, true, true, true, true, false),
            FeatureState::Configured,
        );
    }

    #[test]
    fn direct_scanout_path_is_available_without_a_visible_candidate() {
        use oblivion_one::control_snapshots::FeatureState;

        assert_eq!(
            direct_scanout_feature_state(true, false, false, true, true, true, true, true),
            FeatureState::Available,
        );
    }

    #[test]
    fn direct_scene_rejections_remain_distinct_in_runtime_counters() {
        use oblivion_one::compositor::DirectScanoutSceneRejection::*;
        let rejections = [
            OwnerMissing,
            OwnerMinimized,
            OwnerDoesNotCoverOutput,
            OwnerRootBufferMissing,
            OwnerTreeHasAdditionalSurface,
            OwnerTreeContentAboveSource,
            NoOutputCoveringApplication,
            EffectRequiresComposition,
            OverlayVisible,
            FullscreenUnderlayVisible,
            ApplicationContentAbove,
            ServerSideDecorationVisible,
            PopupVisible,
            NonDmabuf,
            FormatNotProvenOpaque,
            ColorRequiresComposition,
            BufferSizeMismatch,
            BufferScaleUnsupported,
            BufferTransformUnsupported,
            ViewportSourceNonIdentity,
            ViewportDestinationNonIdentity,
            VisualClipPresent,
            PresentationClip,
            PlacementMismatch,
            ResizePreviewActive,
            AnimationTransform,
            PresentationOpacity,
            LifecycleAnimation,
            WindowExitAnimation,
            WorkspacePresentationTransition,
            WorkspaceOverview,
            SpecialWorkspacePresentationTransition,
            SpecialWorkspaceDim,
            PendingOrUnpublishedWork,
        ];
        let mut seen = (1_u64 << 14) - 1;
        for rejection in rejections {
            let name = rejection.as_str();
            let (actual, bit) = direct_blocker(name);
            assert_eq!(actual, name);
            assert_eq!(bit.count_ones(), 1);
            assert_eq!(seen & bit, 0, "duplicate blocker {name}");
            seen |= bit;
        }
        assert_eq!(direct_blocker("unknown"), ("candidate_rejected", 1 << 9));
    }

    #[test]
    fn direct_blockers_have_stable_names_and_distinct_bits() {
        assert_eq!(
            direct_blocker("primary_in_fence_payload_missing"),
            ("primary_in_fence_payload_missing", 1 << 49)
        );
        assert_eq!(
            direct_blocker("direct_qualified_reservation_unavailable"),
            ("direct_qualified_reservation_unavailable", 1 << 50)
        );
        assert_eq!(
            direct_blocker("direct_validation_cooldown"),
            ("direct_validation_cooldown", 1 << 51)
        );
        assert_eq!(
            direct_blocker("worker_unavailable"),
            ("worker_unavailable", 1 << 5)
        );
        assert_ne!(
            direct_blocker("test_only_rejected").1,
            direct_blocker("real_submit_rejected").1
        );
        assert_eq!(
            direct_blocker("primary_plane_format_modifier_unsupported"),
            ("primary_plane_format_modifier_unsupported", 1 << 11)
        );
    }
}
