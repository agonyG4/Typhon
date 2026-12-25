use serde::{Deserialize, Deserializer, Serialize};

pub const MAX_CONTROL_OUTPUTS: usize = 32;
pub const MAX_CONTROL_OUTPUT_MODES: usize = 128;
pub const MAX_CONTROL_WINDOWS: usize = 4096;
pub const MAX_CONTROL_DOCTOR_CHECKS: usize = 128;
pub const MAX_CONTROL_NAME_BYTES: usize = 256;
pub const MAX_CONTROL_TITLE_BYTES: usize = 1024;
pub const MAX_CONTROL_DETAIL_BYTES: usize = 4096;
pub const SNAPSHOT_RESPONSE_OVERHEAD_BYTES: usize = 8192;
pub const MAX_WINDOWS_SNAPSHOT_BYTES: usize =
    crate::control::MAX_RESPONSE_BYTES.saturating_sub(SNAPSHOT_RESPONSE_OVERHEAD_BYTES);

fn deserialize_required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum ControlSessionState {
    Active,
    Suspended,
    Recovering,
    Failed,
}

impl ControlSessionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::Recovering => "recovering",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum DoctorSeverity {
    Ok,
    Warning,
    Error,
}

impl DoctorSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum WindowKindSnapshot {
    XdgToplevel,
    X11,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum FeatureState {
    Unavailable,
    Configured,
    Available,
    Active,
    Degraded,
}

impl FeatureState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Configured => "configured",
            Self::Available => "available",
            Self::Active => "active",
            Self::Degraded => "degraded",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum CursorBackendSnapshot {
    Hardware,
    Software,
    Hidden,
    Unavailable,
}

impl CursorBackendSnapshot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hardware => "hardware",
            Self::Software => "software",
            Self::Hidden => "hidden",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum CursorConfigSource {
    Default,
    Config,
    Control,
}

impl CursorConfigSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Config => "config",
            Self::Control => "control",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum CursorPersistenceSnapshot {
    Saved,
    Missing,
    Invalid,
    Insecure,
    WriteFailed,
}

impl CursorPersistenceSnapshot {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Saved => "saved",
            Self::Missing => "missing",
            Self::Invalid => "invalid",
            Self::Insecure => "insecure",
            Self::WriteFailed => "write_failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum CursorAssetSource {
    SystemTheme,
    BuiltinFallback,
}

impl CursorAssetSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SystemTheme => "system_theme",
            Self::BuiltinFallback => "builtin_fallback",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ControlWindowId(pub u64);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct VersionSnapshot {
    pub protocol_version: u32,
    pub compositor_name: String,
    pub compositor_version: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub git_commit: Option<String>,
    pub build_profile: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub rustc_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct XwaylandStatusSnapshot {
    pub configured: bool,
    pub state: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ControlStatusSnapshot {
    pub endpoint_active: bool,
    pub client_count: u32,
    pub accepted: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ControllerObserverSnapshot {
    pub policy: String,
    pub connected_devices: u32,
    pub device_opens: u64,
    pub device_closes: u64,
    pub raw_events: u64,
    pub logical_frames: u64,
    pub activity_transitions: u64,
    pub semantic_frames: u64,
    pub semantic_transitions: u64,
    pub drain_budget_exhaustions: u64,
    pub backlog_continuations: u64,
    #[serde(default)]
    pub synchronization_recoveries: Option<u64>,
    pub read_failures: u64,
    pub hotplug_failures: u64,
}

impl Default for ControllerObserverSnapshot {
    fn default() -> Self {
        Self {
            policy: "off".to_string(),
            connected_devices: 0,
            device_opens: 0,
            device_closes: 0,
            raw_events: 0,
            logical_frames: 0,
            activity_transitions: 0,
            semantic_frames: 0,
            semantic_transitions: 0,
            drain_budget_exhaustions: 0,
            backlog_continuations: 0,
            synchronization_recoveries: None,
            read_failures: 0,
            hotplug_failures: 0,
        }
    }
}

#[cfg(test)]
mod controller_observer_snapshot_tests {
    use super::ControllerObserverSnapshot;

    #[test]
    fn semantic_telemetry_is_serialized_and_defaults_to_zero() {
        let default = ControllerObserverSnapshot::default();
        assert_eq!(default.semantic_frames, 0);
        assert_eq!(default.semantic_transitions, 0);
        let snapshot = ControllerObserverSnapshot {
            semantic_frames: 4,
            semantic_transitions: 7,
            ..ControllerObserverSnapshot::default()
        };

        let encoded = serde_json::to_value(&snapshot).expect("serialize controller telemetry");
        assert_eq!(encoded["semanticFrames"], 4);
        assert_eq!(encoded["semanticTransitions"], 7);
        let decoded: ControllerObserverSnapshot =
            serde_json::from_value(encoded).expect("deserialize controller telemetry");
        assert_eq!(decoded.semantic_frames, 4);
        assert_eq!(decoded.semantic_transitions, 7);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct StatusSnapshot {
    pub instance: String,
    pub wayland_display: String,
    pub uptime_ms: u64,
    pub session_state: ControlSessionState,
    pub shutdown_state: String,
    pub output_count: u32,
    pub mapped_window_count: u32,
    pub minimized_window_count: u32,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub active_window: Option<ControlWindowId>,
    pub xwayland: XwaylandStatusSnapshot,
    pub control: ControlStatusSnapshot,
    #[serde(default)]
    pub controllers: ControllerObserverSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct KeyboardLayoutSnapshot {
    pub effective_index: u32,
    pub locked_index: u32,
    pub layout_count: u32,
    pub layouts: Vec<KeyboardLayoutEntrySnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct KeyboardLayoutEntrySnapshot {
    pub index: u32,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum KeyboardConfigurationSource {
    #[default]
    Default,
    Persisted,
    Environment,
}

impl KeyboardConfigurationSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Persisted => "persisted",
            Self::Environment => "environment",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum KeyboardConfigurationPersistence {
    #[default]
    Missing,
    Persisted,
    Invalid,
    Insecure,
    Unavailable,
}

impl KeyboardConfigurationPersistence {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Persisted => "persisted",
            Self::Invalid => "invalid",
            Self::Insecure => "insecure",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct KeyboardConfigurationValue {
    pub rules: Option<String>,
    pub model: Option<String>,
    pub layout: String,
    pub variant: Option<String>,
    pub options: Option<String>,
    pub repeat_rate: i32,
    pub repeat_delay: i32,
    pub default_layout_index: u32,
    #[serde(default)]
    pub num_lock: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct KeyboardConfigurationSnapshot {
    pub generation: u64,
    pub source: KeyboardConfigurationSource,
    pub persistence: KeyboardConfigurationPersistence,
    pub environment_override_active: bool,
    pub pending: bool,
    pub configuration: KeyboardConfigurationValue,
    pub layout: KeyboardLayoutSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DoctorCheck {
    pub id: String,
    pub severity: DoctorSeverity,
    pub summary: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub detail: Option<String>,
}

#[cfg(test)]
mod doctor_schema_tests {
    use super::DoctorCheck;
    use serde_json::json;

    #[test]
    fn doctor_check_requires_the_detail_field_on_the_wire() {
        let result = serde_json::from_value::<DoctorCheck>(json!({
            "id": "cursor.configuration",
            "severity": "ok",
            "summary": "ready"
        }));

        assert!(result.is_err());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DoctorSnapshot {
    pub healthy: bool,
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ModeSnapshot {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct OutputModeSnapshot {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_millihz: u32,
    pub preferred: bool,
    pub interlaced: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum OutputTransformSnapshot {
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ScaleMutationCapabilitySnapshot {
    pub supported: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub min_milli: Option<u32>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub max_milli: Option<u32>,
    pub values_milli: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct TransformMutationCapabilitySnapshot {
    pub supported: bool,
    pub transforms: Vec<OutputTransformSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct OutputMutationCapabilitiesSnapshot {
    pub mode_selection_supported: bool,
    pub scale: ScaleMutationCapabilitySnapshot,
    pub transform: TransformMutationCapabilitySnapshot,
    pub enable_disable_supported: bool,
    pub topology_supported: bool,
    pub vrr_mutation_supported: bool,
    pub color_depth_bits: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct PositionSnapshot {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct PhysicalSizeSnapshot {
    pub width_mm: u32,
    pub height_mm: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct FeatureStateSnapshot {
    pub state: FeatureState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct OutputSnapshot {
    pub id: String,
    pub name: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub make: Option<String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub model: Option<String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub serial: Option<String>,
    pub enabled: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub current_mode: Option<ModeSnapshot>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub physical_size_mm: Option<PhysicalSizeSnapshot>,
    pub configuration_generation: u64,
    pub scale_milli: u32,
    pub transform: OutputTransformSnapshot,
    pub color_depth_bits: u8,
    pub mutation_capabilities: OutputMutationCapabilitiesSnapshot,
    pub position: PositionSnapshot,
    pub focused: bool,
    pub backend: String,
    pub vrr: FeatureStateSnapshot,
    pub direct_scanout: FeatureStateSnapshot,
    pub modes: Vec<OutputModeSnapshot>,
    pub modes_truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum OutputTransactionStateSnapshot {
    PendingConfirmation,
    PersistencePending,
    RollingBack,
    RollbackFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct OutputTransactionSnapshot {
    pub id: u64,
    pub output_id: String,
    pub state: OutputTransactionStateSnapshot,
    pub applied_configuration_generation: u64,
    pub remaining_ms: u32,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct OutputListSnapshot {
    pub outputs: Vec<OutputSnapshot>,
    pub total: u32,
    pub truncated: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub transaction: Option<OutputTransactionSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct GeometrySnapshot {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WindowSnapshot {
    pub id: ControlWindowId,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub app_id: Option<String>,
    pub title: String,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub pid: Option<u32>,
    pub kind: WindowKindSnapshot,
    pub mapped: bool,
    pub active: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub urgent: Option<bool>,
    pub skip_taskbar: bool,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub workspace: Option<String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub output: Option<String>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub geometry: Option<GeometrySnapshot>,
    #[serde(deserialize_with = "deserialize_required_option")]
    pub focus_serial: Option<u64>,
}

/// Result of `window.move`: the requested root position and whether the
/// placement changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowMoveSnapshot {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub moved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WindowDecorationPolicySnapshot {
    pub id: ControlWindowId,
    pub policy: String,
    pub effective_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WindowListSnapshot {
    pub windows: Vec<WindowSnapshot>,
    pub total: u32,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct ActiveWindowSnapshot {
    #[serde(deserialize_with = "deserialize_required_option")]
    pub window: Option<WindowSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct CursorSnapshot {
    pub desired_theme: String,
    pub desired_size_px: u32,
    pub active_theme: String,
    pub active_size_px: u32,
    pub generation: u64,
    pub backend: CursorBackendSnapshot,
    pub source: CursorConfigSource,
    pub persistence: CursorPersistenceSnapshot,
    pub asset_source: CursorAssetSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DecorationThemeSnapshot {
    pub selected_theme: String,
    pub active_theme: String,
    pub schema_version: u32,
    pub generation: u64,
    pub source: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DecorationThemeListSnapshot {
    pub themes: Vec<String>,
    pub selected_theme: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WallpaperDescriptorSnapshot {
    pub kind: String,
    pub source_kind: String,
    #[serde(default)]
    pub origin: String,
    pub fit: String,
    pub scope: String,
    pub logical_id: String,
    pub source: String,
    #[serde(default)]
    pub resolved_source: String,
    #[serde(default)]
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WallpaperSnapshot {
    pub configured: Option<WallpaperDescriptorSnapshot>,
    pub factory_default: WallpaperDescriptorSnapshot,
    pub effective: WallpaperDescriptorSnapshot,
    pub state: String,
    pub fallback: String,
    pub generation: u64,
    pub error_code: String,
    pub last_error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WallpaperListSnapshot {
    pub wallpapers: Vec<WallpaperDescriptorSnapshot>,
    pub snapshot: WallpaperSnapshot,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct TimingSummarySnapshot {
    pub count: u64,
    pub total_us: u64,
    pub last_us: u64,
    pub mean_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct SignedTimingSummarySnapshot {
    pub count: u64,
    pub total_us: i64,
    pub last_us: i64,
    pub mean_us: i64,
    pub p50_us: i64,
    pub p95_us: i64,
    pub p99_us: i64,
    pub min_us: i64,
    pub max_us: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct RepaintPerformanceSnapshot {
    pub skip_frames: u64,
    pub partial_frames: u64,
    pub full_frames: u64,
    pub buffer_age_buckets: std::collections::BTreeMap<String, u64>,
    pub partial_repair_pixels: u64,
    pub full_output_pixels: u64,
    #[serde(default)]
    pub base_region_plan_builds: u64,
    #[serde(default)]
    pub base_region_cache_hits: u64,
    #[serde(default)]
    pub base_region_cache_saved_pairs: u64,
    #[serde(default)]
    pub base_region_incremental_reused_repairs: u64,
    #[serde(default)]
    pub base_region_spatial_queries: u64,
    #[serde(default)]
    pub base_region_spatial_index_builds: u64,
    #[serde(default)]
    pub base_region_spatial_skipped_commands: u64,
    #[serde(default)]
    pub base_region_spatial_skipped_pairs: u64,
    #[serde(default)]
    pub draw_command_surface_cache_hits: u64,
    #[serde(default)]
    pub draw_command_surface_cache_misses: u64,
    #[serde(default)]
    pub draw_command_surface_cache_bypasses: u64,
    #[serde(default)]
    pub draw_command_surface_cache_suspended: u64,
    #[serde(default)]
    pub blur_dependency_cache_hits: u64,
    #[serde(default)]
    pub blur_dependency_cache_misses: u64,
    #[serde(default)]
    pub blur_dependency_cache_bypasses: u64,
    #[serde(default)]
    pub blur_dependency_cache_admissions: u64,
    #[serde(default)]
    pub checkpoint_snapshot_builds: u64,
    #[serde(default)]
    pub checkpoint_snapshot_bypasses: u64,
    #[serde(default)]
    pub checkpoint_arena_reused_commands: u64,
    #[serde(default)]
    pub checkpoint_arena_reserved_bytes: u64,
    pub full_repaint_reasons: std::collections::BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(default, deny_unknown_fields)]
pub struct SampleWindowDiagnostics {
    pub count: usize,
    pub latest_ns: u64,
    pub p50_ns: u64,
    pub p90_ns: u64,
    pub p95_ns: u64,
    pub p99_ns: u64,
    pub max_ns: u64,
    pub over_refresh_samples: usize,
    pub over_two_refresh_samples: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum BranchRiskSource {
    #[default]
    None,
    RecentP95,
    PositiveDeviation,
    EvidenceCeiling,
}

impl BranchRiskSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::RecentP95 => "recent_p95",
            Self::PositiveDeviation => "positive_deviation",
            Self::EvidenceCeiling => "evidence_ceiling",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(default, deny_unknown_fields)]
pub struct BranchRiskDiagnostics {
    pub window: SampleWindowDiagnostics,
    pub ewma_ns: u64,
    pub upper_positive_deviation_ns: u64,
    pub central_risk_ns: u64,
    pub selected_risk_ns: u64,
    pub selected_source: BranchRiskSource,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(default, deny_unknown_fields)]
pub struct ExactParallelDiagnostics {
    pub render_ready: BranchRiskDiagnostics,
    pub queue_ready: BranchRiskDiagnostics,
    pub composite_to_rendered_observed: SampleWindowDiagnostics,
    pub post_render_handoff: SampleWindowDiagnostics,
    pub fence_after_rendered_observed: SampleWindowDiagnostics,
    pub rendered_observed_after_fence: SampleWindowDiagnostics,
    pub queue_before_fence_samples: usize,
    pub fence_before_queue_samples: usize,
    pub equal_samples: usize,
    pub decomposition_invalid_samples: u64,
    pub deferred_ready_to_authority_observed: SampleWindowDiagnostics,
    pub deferred_authority_to_bind_committed: SampleWindowDiagnostics,
    pub deferred_bind_committed_to_worker_queue: SampleWindowDiagnostics,
    pub deferred_o1_decomposition_samples: u64,
    pub deferred_o1_predecessor_pageflip_bind_samples: u64,
    pub deferred_o1_render_completion_bind_samples: u64,
    pub deferred_o1_decomposition_invalid_samples: u64,
    pub deferred_o1_binding_timestamp_unavailable_samples: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct BufferingPerformanceSnapshot {
    pub reactive_double_frames: u64,
    pub predictive_triple_frames: u64,
    pub future_primary_credit: u8,
    #[serde(default)]
    pub desired_future_primary_credit: u8,
    #[serde(default)]
    pub credit_release_clean_opportunities: u8,
    #[serde(default)]
    pub credit_release_horizon: u8,
    pub extra_credit_grants: u64,
    pub extra_credit_revokes: u64,
    pub o1_credit2_useful_hits: u64,
    pub o1_credit2_unnecessary_hits: u64,
    pub o1_credit2_ineffective_misses: u64,
    pub o1_credit2_granted_not_consumed: u64,
    pub o1_credit2_drain_events: u64,
    pub o1_credit2_refill_suppressed_while_draining: u64,
    pub pre_render_abandoned: u64,
    #[serde(alias = "predictedRenderReadyServiceNs")]
    pub predicted_independent_render_ready_service_ns: u64,
    #[serde(alias = "predictedKmsLeadNs")]
    pub predicted_independent_kms_lead_ns: u64,
    #[serde(default)]
    pub predicted_independent_total_service_ns: u64,
    /// Selected total from the exact parallel branch model when warm.
    #[serde(default)]
    pub predicted_warm_parallel_total_service_ns: u64,
    #[serde(default)]
    pub predicted_cold_wake_guard: bool,
    #[serde(default)]
    pub predicted_estimator_mode: String,
    #[serde(default)]
    pub predicted_exact_render_ready_risk_ns: u64,
    #[serde(default)]
    pub predicted_exact_queue_ready_risk_ns: u64,
    #[serde(default)]
    pub predicted_parallel_service_ns: u64,
    #[serde(default)]
    pub predicted_parallel_samples: u64,
    #[serde(default)]
    pub exact_parallel_diagnostics: ExactParallelDiagnostics,
    #[serde(default)]
    pub predicted_main_event_loop_wake_guard_ns: u64,
    #[serde(default)]
    pub predicted_worker_submit_wake_lateness_ns: u64,
    #[serde(default)]
    pub predicted_kms_dispatch_budget_ns: u64,
    #[serde(default)]
    pub predicted_kms_apply_guard_ns: u64,
    #[serde(default)]
    pub predicted_independent_p90_floor_ns: u64,
    #[serde(default)]
    pub predicted_worker_non_ioctl_lead_ns: u64,
    #[serde(default)]
    pub predicted_miss_recovery_remaining: u64,
    pub predicted_total_service_ns: u64,
    pub last_overlap_required_ns: u64,
    pub positive_overlap_observations: u64,
    pub nonpositive_overlap_observations: u64,
    pub render_ahead_attempts: u64,
    pub render_ahead_ready: u64,
    pub ready_submits: u64,
    pub triple_entries_predicted: u64,
    pub triple_entries_render_miss: u64,
    pub triple_entries_submit_miss: u64,
    pub triple_entries_presentation_miss: u64,
    pub triple_exits: u64,
    #[serde(default)]
    pub ready_pull_in_attempts: u64,
    #[serde(default)]
    pub ready_pull_in_successes: u64,
    #[serde(default)]
    pub ready_pull_in_rejected_too_late: u64,
    #[serde(default)]
    pub ready_pull_in_rejected_owned: u64,
    #[serde(default)]
    pub ready_pull_in_rejected_identity: u64,
    #[serde(default)]
    pub ready_pull_in_advanced_intervals: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WorkerTimingPerformanceSnapshot {
    pub submit_wake_lateness: SignedTimingSummarySnapshot,
    pub pre_submit_duration: TimingSummarySnapshot,
    pub dispatch_duration: TimingSummarySnapshot,
    pub ioctl_duration: TimingSummarySnapshot,
    pub queue_residency: TimingSummarySnapshot,
    pub submit_earliness: SignedTimingSummarySnapshot,
    pub submit_return_earliness: SignedTimingSummarySnapshot,
    pub submit_ack_delay: TimingSummarySnapshot,
    pub pageflip_ack_delay: TimingSummarySnapshot,
    pub test_only_duration: TimingSummarySnapshot,
    pub dispatch_budget_us: u64,
    #[serde(default)]
    pub dispatch_tail_guard_us: u64,
    #[serde(default)]
    pub dispatch_deadline_overrun_us: u64,
    #[serde(default)]
    pub dispatch_tail_guard_increases: u64,
    #[serde(default)]
    pub dispatch_tail_guard_decays: u64,
    #[serde(default)]
    pub dispatch_tail_guard_cap_hits: u64,
    pub late_before_ioctl: u64,
    pub late_after_ioctl: u64,
    pub test_only_count: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct KmsPerformanceSnapshot {
    pub mode_refresh_interval_ns: u64,
    pub mode_blanking_interval_ns: Option<u64>,
    pub base_apply_guard_ns: u64,
    pub adaptive_apply_guard_ns: u64,
    pub total_apply_guard_ns: u64,
    #[serde(default)]
    pub primary_dispatch_budget_us: u64,
    #[serde(default)]
    pub primary_dispatch_tail_guard_us: u64,
    #[serde(default)]
    pub primary_apply_guard_us: u64,
    #[serde(default)]
    pub cursor_prepare_budget_us: u64,
    #[serde(default)]
    pub cursor_dispatch_budget_us: u64,
    #[serde(default)]
    pub cursor_dispatch_tail_guard_us: u64,
    #[serde(default)]
    pub cursor_apply_guard_us: u64,
    #[serde(default)]
    pub cursor_total_lead_us: u64,
    #[serde(default)]
    pub cursor_target_hits: u64,
    #[serde(default)]
    pub cursor_dispatch_misses: u64,
    #[serde(default)]
    pub cursor_apply_misses: u64,
    #[serde(default)]
    pub cursor_unreachable_targets: u64,
    #[serde(default)]
    pub cursor_recovery_clean_hits: u64,
    #[serde(default)]
    pub cursor_guard_increases: u64,
    #[serde(default)]
    pub cursor_guard_decays: u64,
    #[serde(default)]
    pub cursor_guard_age_ms: u64,
    pub target_hits: u64,
    pub pre_render_unreachable: u64,
    pub render_readiness_misses: u64,
    pub dispatch_misses: u64,
    pub apply_guard_misses: u64,
    pub worker_jobs_enqueued: u64,
    pub worker_jobs_submitted: u64,
    #[serde(default)]
    pub worker_eventfd_writes: u64,
    #[serde(default)]
    pub worker_eventfd_coalesced: u64,
    #[serde(default)]
    pub property_delta_omissions: u64,
    #[serde(default)]
    pub overlay_test_cache_hits: u64,
    #[serde(default)]
    pub overlay_rejection_cache_hits: u64,
    #[serde(default)]
    pub overlay_rejection_cache_records: u64,
    #[serde(default)]
    pub overlay_subset_retries: u64,
    #[serde(default)]
    pub overlay_full_fallbacks: u64,
    #[serde(default)]
    pub property_delta_invalidations: u64,
    #[serde(default)]
    pub cursor_sidecar_promotion_deferrals: u64,
    #[serde(default)]
    pub cursor_sidecars_claimed: u64,
    #[serde(default)]
    pub cursor_sidecars_promoted: u64,
    pub worker_jobs_rejected: u64,
    pub worker_late_wakeups: u64,
    pub worker_submit_duration_max_us: u64,
    pub worker_queue_residency_max_us: u64,
    pub worker_queue_depth_max: u64,
    pub worker_timing: WorkerTimingPerformanceSnapshot,
    pub main_loop_wake_lateness_p50_us: u64,
    pub main_loop_wake_lateness_p95_us: u64,
    pub main_loop_wake_lateness_p99_us: u64,
    pub main_loop_target_slip_p50_us: u64,
    pub main_loop_target_slip_p95_us: u64,
    pub main_loop_target_slip_p99_us: u64,
    pub pageflip_interval_p50_us: u64,
    pub pageflip_interval_p95_us: u64,
    pub pageflip_interval_p99_us: u64,
    #[serde(default)]
    pub active_pageflip_interval_p50_us: u64,
    #[serde(default)]
    pub active_pageflip_interval_p95_us: u64,
    #[serde(default)]
    pub active_pageflip_interval_p99_us: u64,
    pub commit_to_present_p50_us: u64,
    pub commit_to_present_p95_us: u64,
    pub commit_to_present_p99_us: u64,
    pub missed_refresh_1x: u64,
    pub missed_refresh_2x: u64,
    pub missed_refresh_3x_or_more: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
#[serde(deny_unknown_fields)]
pub struct ResourceEfficiencyPerformanceSnapshot {
    /// Last resolved native scene's fail-closed flags (not a presentation).
    pub frame_occlusion_native_blockers: u64,
    pub frame_occlusion_native_covered_surfaces: u64,
    pub frame_occlusion_policy_eligible: bool,
    pub frame_occlusion_certified_surfaces: u64,
    pub frame_occlusion_cache_hits: u64,
    pub frame_occlusion_replans: u64,
    pub frame_occlusion_reclassifications: u64,
    pub frame_occlusion_callbacks_deferred: u64,
    pub frame_occluded_roots: u64,
    pub native_cycles: u64,
    pub input_ready: u64,
    pub raw_input_events: u64,
    pub coalesced_input_events: u64,
    pub pointer_samples: u64,
    pub primary_scene_attempts: u64,
    pub primary_scene_renders: u64,
    pub primary_scene_submits: u64,
    pub cursor_only_opportunities: u64,
    pub cursor_only_submits: u64,
    pub protocol_only_completions: u64,
    pub pure_input_completions: u64,
    pub input_only_cycles: u64,
    pub wayland_read_dispatch_cycles: u64,
    /// Actual server dispatch passes, independent of reactor readiness.
    pub wayland_dispatch_passes: u64,
    /// Passes that accepted no clients and dispatched no protocol requests.
    pub wayland_empty_dispatch_passes: u64,
    pub wayland_dispatched_requests: u64,
    pub wayland_client_dispatch_attempts: u64,
    pub wayland_client_dispatch_productive: u64,
    /// System libwayland dispatch calls; per-request counters are unavailable.
    pub wayland_backend_dispatch_calls: u64,
    #[serde(default)]
    pub wayland_backend_flush_calls: u64,
    #[serde(default)]
    pub wayland_input_flush_coalesced: u64,
    pub timer_settime_calls: u64,
    pub timer_unchanged_skips: u64,
    pub inline_render_fence_samples: u64,
    pub server_tick_calls: u64,
    pub client_flushes: u64,
    pub hit_test_locality: u64,
    pub hit_test_full_scans: u64,
    pub xwayland_sync_requests: u64,
    pub xwayland_reconciliations: u64,
    pub xwayland_unchanged_skips: u64,
    pub xwayland_environment_materializations: u64,
    pub pacing_progressions: u64,
    pub acquire_prepare_runs: u64,
    pub acquire_prepare_skips: u64,
    pub explicit_sync_service_runs: u64,
    pub frame_prepare_runs: u64,
    pub surface_pacing_service_runs: u64,
    pub commit_timing_planning_replans: u64,
    pub presentation_planning_runs: u64,
    pub presentation_planning_skips: u64,
    /// Skips where the kernel already held the frame and the wake only
    /// reported its submission or render fence.
    pub presentation_sync_fast_paths: u64,
    /// Idle plans answered from the last one: nothing changed, or only client
    /// content changed behind a saturated output lane.
    pub plan_reuse_unchanged: u64,
    pub plan_reuse_saturated: u64,
    /// Plans that ran because their inputs changed, or could not be reused.
    pub plan_reuse_missed: u64,
    pub plan_reuse_ineligible: u64,
    /// Reuses checked against a real plan, and how many were wrong.
    pub plan_reuse_audits: u64,
    pub plan_reuse_mismatches: u64,
    /// Primary scenes resolved for composition, and how many of those found
    /// no primary work (empty damage) and were dropped unrendered.
    pub scene_resolves: u64,
    pub scene_resolves_without_primary_work: u64,
    /// Native cycles per reactor wake-reason bit (`WakeReasons` bit index),
    /// all cycles and cycles that ended with no output work.
    pub wake_reason_cycles: [u64; 24],
    pub idle_wake_reason_cycles: [u64; 24],
    /// WakeReasons bits 24 (wallpaper) and 25 (wallpaper discovery).
    pub wallpaper_wake_reason_cycles: [u64; 2],
    pub idle_wallpaper_wake_reason_cycles: [u64; 2],
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct KmsBufferReleaseSnapshot {
    #[serde(alias = "kmsBufferOwners")]
    pub owners: u64,
    #[serde(alias = "kmsReleaseBlocks")]
    pub blocked: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct PerformanceSnapshot {
    pub compositor_cpu_render: TimingSummarySnapshot,
    pub repaint: RepaintPerformanceSnapshot,
    pub buffering: BufferingPerformanceSnapshot,
    pub kms: KmsPerformanceSnapshot,
    pub resource_efficiency: ResourceEfficiencyPerformanceSnapshot,
    #[serde(default)]
    pub gpu_residency: crate::gpu_residency::GpuResidencySnapshot,
    #[serde(default, alias = "gpuTimelineRelease")]
    pub kms_buffer_release: KmsBufferReleaseSnapshot,
    pub timing_scopes: std::collections::BTreeMap<String, TimingSummarySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct TrustedEffectsReloadSnapshot {
    pub manifest_path: String,
    pub generation: u64,
    pub effect_count: usize,
}

/// Live triple-buffering and KMS commit worker policies.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct PresentationPolicySnapshot {
    pub triple_buffering: String,
    pub buffering_mode: String,
    pub kms_worker: String,
    pub kms_worker_transport: String,
    pub held_commits: String,
    pub credit_grant: String,
    pub render_start: String,
    /// None means the connected compositor does not expose this policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_ready_cursor_bypass: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactive_cursor_latch: Option<bool>,
    /// `off`, `half` or `frame`: how pointer motion reaches the reactor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_motion_batching: Option<String>,
    /// `off`, `verify` or `on`: reuse of plans that decided nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_reuse: Option<String>,
    /// `lead` or `admission`: when interactive resize configures go out.
    #[serde(default)]
    pub resize_configure: String,
    /// `preview` or `client`: whether the resize box follows the pointer or
    /// the client's committed size.
    #[serde(default)]
    pub resize_visual: String,
}

/// The effect demand planner selected at runtime.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct EffectsPlannerSnapshot {
    pub planner: String,
}

/// Retained effect outputs: switch state and cumulative counters.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct EffectsRetainedSnapshot {
    pub enabled: bool,
    pub graphs: u64,
    pub hits: u64,
    pub candidates: u64,
    /// Cumulative executed effect passes; absent from older compositors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_counters: Option<serde_json::Value>,
}

/// Kawase depth of the builtin material.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct EffectsPassesSnapshot {
    pub passes: u8,
    pub default_passes: u8,
}

/// Whether the per-transaction presentation trace is being written.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct PresentationTraceSnapshot {
    pub active: bool,
    pub path: Option<String>,
}

/// A requested PNG export of the animated (native) wallpaper frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct WallframeSnapshot {
    /// A native wallpaper session exists and will write the next frame.
    pub active: bool,
    pub path: String,
}

/// Compositor-managed display white point (CRTC CTM).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DisplayWhitepointSnapshot {
    /// The output exposes a CTM the compositor can program.
    pub supported: bool,
    /// The compositor owns the CTM (false until the first set).
    pub managed: bool,
    /// Target white chromaticity; D65 when no transform is active.
    pub x: f64,
    pub y: f64,
    /// Approximate correlated color temperature of `x`/`y`.
    pub kelvin: f64,
    /// Per-channel gains programmed into the CTM diagonal.
    pub gains: [f64; 3],
}

/// Compositor-managed saturation, applied after the white point in the CTM.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DisplaySaturationSnapshot {
    /// The output exposes a CTM the compositor can program.
    pub supported: bool,
    /// Chroma factor: 0 grayscale, 1 unchanged, 2 doubled.
    pub saturation: f64,
    pub min: f64,
    pub max: f64,
}

/// Compositor-managed Night Shift warmth layered over the white point.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DisplayNightShiftSnapshot {
    /// The output exposes a CTM the compositor can program.
    pub supported: bool,
    /// Night Shift currently tints the display.
    pub active: bool,
    /// Correlated color temperature Night Shift targets (6500 K when off).
    pub kelvin: f64,
    /// Per-channel gains Night Shift multiplies into the CTM diagonal.
    pub gains: [f64; 3],
}

/// Panel power as reported by `display.power.get` and `.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DisplayPowerSnapshot {
    /// `on`, `turning_off` (waiting for queued frames) or `off`.
    pub state: String,
    /// Whether this session can turn the panel off right now.
    pub supported: bool,
}

/// Adaptive Sync (VRR) policy as reported by `display.vrr.get` and `.set`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct DisplayVrrSnapshot {
    /// `off`, `auto` or `on`.
    pub policy: String,
    /// `environment`, `saved` or `default`: where the active policy came from.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_control: Option<RefreshControlSnapshot>,
}

/// Capabilities of a connector/CRTC pair, not measured instantaneous Hz.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RefreshControlSnapshot {
    pub method: crate::native::refresh_control::RefreshControlMethod,
    pub explicit_rate_supported: bool,
    pub passive_signalling_supported: bool,
    pub active_mode_millihz: u32,
    pub configured_min_hz: Option<u32>,
    pub range_source: String,
}

/// Rounded window corner configuration as reported by `astreactl corners`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowCornersSnapshot {
    /// Corner radius of ordinary windows, in logical pixels.
    pub radius: f32,
    /// Largest accepted radius.
    pub max_radius: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum AstreactlResult {
    Version(VersionSnapshot),
    Status(StatusSnapshot),
    Doctor(DoctorSnapshot),
    Outputs(OutputListSnapshot),
    Windows(WindowListSnapshot),
    WindowDecorationPolicy(WindowDecorationPolicySnapshot),
    WindowMove(WindowMoveSnapshot),
    ActiveWindow(ActiveWindowSnapshot),
    KeyboardLayout(KeyboardLayoutSnapshot),
    KeyboardConfiguration(KeyboardConfigurationSnapshot),
    Cursor(CursorSnapshot),
    Performance(Box<PerformanceSnapshot>),
    DecorationTheme(DecorationThemeSnapshot),
    DecorationThemes(DecorationThemeListSnapshot),
    TrustedEffects(TrustedEffectsReloadSnapshot),
    EffectsPlanner(EffectsPlannerSnapshot),
    EffectsRetained(EffectsRetainedSnapshot),
    EffectsPasses(EffectsPassesSnapshot),
    Blur(crate::blur_policy::BlurPolicySnapshot),
    Corners(WindowCornersSnapshot),
    Animation(crate::animation_control::AnimationControlSnapshot),
    PresentationPolicy(PresentationPolicySnapshot),
    PresentationTrace(PresentationTraceSnapshot),
    WallframeSnapshot(WallframeSnapshot),
    WallpaperColor(serde_json::Value),
    DisplayWhitepoint(DisplayWhitepointSnapshot),
    DisplayNightShift(DisplayNightShiftSnapshot),
    DisplaySaturation(DisplaySaturationSnapshot),
    DisplayVrr(DisplayVrrSnapshot),
    DisplayPower(DisplayPowerSnapshot),
    Wallpaper(WallpaperSnapshot),
    WallpaperList(WallpaperListSnapshot),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotBudget {
    remaining: usize,
}

impl SnapshotBudget {
    pub const fn windows() -> Self {
        Self {
            remaining: MAX_WINDOWS_SNAPSHOT_BYTES,
        }
    }

    pub const fn remaining(self) -> usize {
        self.remaining
    }

    pub fn reserve(&mut self, bytes: usize) -> bool {
        if bytes > self.remaining {
            return false;
        }
        self.remaining -= bytes;
        true
    }
}

pub fn bounded_window_list<I>(
    total: u32,
    snapshots: I,
) -> Result<WindowListSnapshot, serde_json::Error>
where
    I: IntoIterator<Item = WindowSnapshot>,
{
    let mut budget = SnapshotBudget::windows();
    let _ = budget.reserve(2);
    let mut windows = Vec::new();
    let mut truncated = false;
    for (index, window) in snapshots.into_iter().enumerate() {
        if index >= MAX_CONTROL_WINDOWS {
            truncated = true;
            break;
        }
        let object_bytes = serde_json::to_vec(&window)?;
        let separator_bytes = usize::from(!windows.is_empty());
        if !budget.reserve(object_bytes.len() + separator_bytes) {
            truncated = true;
            break;
        }
        windows.push(window);
    }
    Ok(WindowListSnapshot {
        windows,
        total,
        truncated,
    })
}

pub fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_snapshot_serialization_keeps_the_strict_v1_schema() {
        let v1 = serde_json::json!({
            "id": 7,
            "appId": null,
            "title": "Game",
            "pid": null,
            "kind": "xdg_toplevel",
            "mapped": true,
            "active": false,
            "minimized": false,
            "maximized": false,
            "fullscreen": false,
            "urgent": null,
            "skipTaskbar": false,
            "workspace": null,
            "output": null,
            "geometry": null,
            "focusSerial": null
        });

        let snapshot = serde_json::from_value::<WindowSnapshot>(v1.clone())
            .expect("the established version-one window shape is accepted");

        assert_eq!(serde_json::to_value(snapshot).unwrap(), v1);
    }

    #[test]
    fn output_snapshot_uses_strict_camel_case_mode_and_physical_fields() {
        let snapshot = OutputListSnapshot {
            outputs: vec![OutputSnapshot {
                id: String::from("output-7"),
                name: String::from("DP-1"),
                make: None,
                model: None,
                serial: None,
                enabled: true,
                current_mode: Some(ModeSnapshot {
                    id: 9,
                    width: 1920,
                    height: 1080,
                    refresh_millihz: 165_000,
                }),
                physical_size_mm: Some(PhysicalSizeSnapshot {
                    width_mm: 600,
                    height_mm: 340,
                }),
                configuration_generation: 1,
                scale_milli: 1000,
                transform: OutputTransformSnapshot::Normal,
                color_depth_bits: 8,
                mutation_capabilities: OutputMutationCapabilitiesSnapshot {
                    mode_selection_supported: false,
                    scale: ScaleMutationCapabilitySnapshot {
                        supported: false,
                        min_milli: None,
                        max_milli: None,
                        values_milli: Vec::new(),
                    },
                    transform: TransformMutationCapabilitySnapshot {
                        supported: false,
                        transforms: Vec::new(),
                    },
                    enable_disable_supported: false,
                    topology_supported: false,
                    vrr_mutation_supported: false,
                    color_depth_bits: vec![8],
                },
                position: PositionSnapshot { x: 0, y: 0 },
                focused: true,
                backend: String::from("atomic"),
                vrr: FeatureStateSnapshot {
                    state: FeatureState::Available,
                },
                direct_scanout: FeatureStateSnapshot {
                    state: FeatureState::Unavailable,
                },
                modes: vec![OutputModeSnapshot {
                    id: 9,
                    width: 1920,
                    height: 1080,
                    refresh_millihz: 165_000,
                    preferred: true,
                    interlaced: false,
                }],
                modes_truncated: false,
            }],
            total: 1,
            truncated: false,
            transaction: None,
        };

        let value = serde_json::to_value(&snapshot).expect("output snapshot serializes");
        assert_eq!(value["outputs"][0]["name"], "DP-1");
        assert_eq!(
            value["outputs"][0]["currentMode"]["refreshMillihz"],
            165_000
        );
        assert_eq!(value["outputs"][0]["physicalSizeMm"]["widthMm"], 600);
        assert_eq!(value["outputs"][0]["modes"][0]["preferred"], true);
        assert_eq!(value["outputs"][0]["modesTruncated"], false);

        let mut missing_modes = value.clone();
        missing_modes["outputs"][0]
            .as_object_mut()
            .expect("output is an object")
            .remove("modes");
        assert!(serde_json::from_value::<OutputListSnapshot>(missing_modes).is_err());

        let mut unknown = value;
        unknown["outputs"][0]["connectorId"] = serde_json::json!(42);
        assert!(serde_json::from_value::<OutputListSnapshot>(unknown).is_err());
    }

    #[test]
    fn snapshot_objects_are_deserializable_and_require_all_fields() {
        let result = serde_json::from_value::<StatusSnapshot>(serde_json::json!({}));
        assert!(result.is_err());
    }

    #[test]
    fn performance_snapshot_round_trips_resource_efficiency_field() {
        let timing = serde_json::json!({
            "count": 0,
            "totalUs": 0,
            "lastUs": 0,
            "meanUs": 0,
            "p50Us": 0,
            "p95Us": 0,
            "p99Us": 0,
            "maxUs": 0,
        });
        let signed_timing = serde_json::json!({
            "count": 0,
            "totalUs": 0,
            "lastUs": 0,
            "meanUs": 0,
            "p50Us": 0,
            "p95Us": 0,
            "p99Us": 0,
            "minUs": 0,
            "maxUs": 0,
        });
        let mut buffering = serde_json::json!({
            "reactiveDoubleFrames": 0,
            "predictiveTripleFrames": 0,
            "futurePrimaryCredit": 2,
            "extraCreditGrants": 0,
            "extraCreditRevokes": 0,
            "o1Credit2UsefulHits": 0,
            "o1Credit2UnnecessaryHits": 0,
            "o1Credit2IneffectiveMisses": 0,
            "o1Credit2GrantedNotConsumed": 0,
            "o1Credit2DrainEvents": 0,
            "o1Credit2RefillSuppressedWhileDraining": 0,
            "preRenderAbandoned": 0,
            "predictedIndependentRenderReadyServiceNs": 0,
            "predictedIndependentKmsLeadNs": 0,
            "predictedColdWakeGuard": true,
            "predictedEstimatorMode": "warm_parallel",
            "desiredFuturePrimaryCredit": 2,
            "creditReleaseCleanOpportunities": 9,
            "creditReleaseHorizon": 10,
            "predictedIndependentTotalServiceNs": 0,
            "predictedWarmParallelTotalServiceNs": 0,
            "predictedIndependentP90FloorNs": 0,
            "predictedWorkerNonIoctlLeadNs": 0,
            "predictedMissRecoveryRemaining": 0,
            "predictedTotalServiceNs": 0,
            "lastOverlapRequiredNs": 0,
            "positiveOverlapObservations": 0,
            "nonpositiveOverlapObservations": 0,
            "renderAheadAttempts": 0,
            "renderAheadReady": 0,
            "readySubmits": 0,
            "tripleEntriesPredicted": 0,
            "tripleEntriesRenderMiss": 0,
            "tripleEntriesSubmitMiss": 0,
            "tripleEntriesPresentationMiss": 0,
            "tripleExits": 0,
        });
        buffering["predictedExactRenderReadyRiskNs"] = serde_json::json!(3000000);
        buffering["predictedExactQueueReadyRiskNs"] = serde_json::json!(1000000);
        buffering["predictedParallelServiceNs"] = serde_json::json!(3500000);
        buffering["predictedParallelSamples"] = serde_json::json!(20);
        buffering["predictedMainEventLoopWakeGuardNs"] = serde_json::json!(200000);
        buffering["predictedWorkerSubmitWakeLatenessNs"] = serde_json::json!(25000);
        buffering["predictedKmsDispatchBudgetNs"] = serde_json::json!(500000);
        buffering["predictedKmsApplyGuardNs"] = serde_json::json!(300000);
        let mut value = serde_json::json!({
            "compositorCpuRender": timing,
            "repaint": {
                "skipFrames": 0,
                "partialFrames": 0,
                "fullFrames": 0,
                "bufferAgeBuckets": {},
                "partialRepairPixels": 0,
                "fullOutputPixels": 0,
                "fullRepaintReasons": {},
            },
            "buffering": buffering,
            "kms": {
                "modeRefreshIntervalNs": 0,
                "modeBlankingIntervalNs": null,
                "baseApplyGuardNs": 0,
                "adaptiveApplyGuardNs": 0,
                "totalApplyGuardNs": 0,
                "targetHits": 0,
                "preRenderUnreachable": 0,
                "renderReadinessMisses": 0,
                "dispatchMisses": 0,
                "applyGuardMisses": 0,
                "workerJobsEnqueued": 0,
                "workerJobsSubmitted": 0,
                "workerJobsRejected": 0,
                "workerLateWakeups": 0,
                "workerSubmitDurationMaxUs": 0,
                "workerQueueResidencyMaxUs": 0,
                "workerQueueDepthMax": 0,
                "workerTiming": {
                    "submitWakeLateness": signed_timing,
                    "preSubmitDuration": timing,
                    "dispatchDuration": timing,
                    "ioctlDuration": timing,
                    "queueResidency": timing,
                    "submitEarliness": signed_timing,
                    "submitReturnEarliness": signed_timing,
                    "submitAckDelay": timing,
                    "pageflipAckDelay": timing,
                    "testOnlyDuration": timing,
                    "dispatchBudgetUs": 0,
                    "lateBeforeIoctl": 0,
                    "lateAfterIoctl": 0,
                    "testOnlyCount": 0,
                },
                "mainLoopWakeLatenessP50Us": 0,
                "mainLoopWakeLatenessP95Us": 0,
                "mainLoopWakeLatenessP99Us": 0,
                "mainLoopTargetSlipP50Us": 0,
                "mainLoopTargetSlipP95Us": 0,
                "mainLoopTargetSlipP99Us": 0,
                "pageflipIntervalP50Us": 0,
                "pageflipIntervalP95Us": 0,
                "pageflipIntervalP99Us": 0,
                "activePageflipIntervalP50Us": 0,
                "activePageflipIntervalP95Us": 0,
                "activePageflipIntervalP99Us": 0,
                "commitToPresentP50Us": 0,
                "commitToPresentP95Us": 0,
                "commitToPresentP99Us": 0,
                "missedRefresh1x": 0,
                "missedRefresh2x": 0,
                "missedRefresh3xOrMore": 0,
            },
            "resourceEfficiency": {
                "nativeCycles": 7,
                "inputReady": 0,
                "rawInputEvents": 0,
                "coalescedInputEvents": 0,
                "pointerSamples": 0,
                "primarySceneAttempts": 0,
                "primarySceneRenders": 0,
                "primarySceneSubmits": 0,
                "cursorOnlyOpportunities": 0,
                "cursorOnlySubmits": 0,
                "protocolOnlyCompletions": 0,
                "pureInputCompletions": 0,
                "inputOnlyCycles": 0,
                "waylandReadDispatchCycles": 0,
                "serverTickCalls": 0,
                "clientFlushes": 0,
                "hitTestLocality": 0,
                "hitTestFullScans": 0,
                "xwaylandSyncRequests": 0,
                "xwaylandReconciliations": 0,
                "xwaylandUnchangedSkips": 0,
                "xwaylandEnvironmentMaterializations": 0,
                "pacingProgressions": 0,
                "acquirePrepareRuns": 0,
                "acquirePrepareSkips": 0,
                "explicitSyncServiceRuns": 0,
                "framePrepareRuns": 0,
                "surfacePacingServiceRuns": 0,
                "commitTimingPlanningReplans": 0,
                "presentationPlanningRuns": 0,
                "presentationPlanningSkips": 0,
                "sceneResolves": 0,
                "sceneResolvesWithoutPrimaryWork": 0,
                "wakeReasonCycles": (vec![0u64; 24]),
                "idleWakeReasonCycles": (vec![0u64; 24]),
            },
            "gpuResidency": crate::gpu_residency::GpuResidencySnapshot::default(),
            "timingScopes": {},
        });

        for key in [
            "readyPullInAttempts",
            "readyPullInSuccesses",
            "readyPullInRejectedTooLate",
            "readyPullInRejectedOwned",
            "readyPullInRejectedIdentity",
            "readyPullInAdvancedIntervals",
        ] {
            value["buffering"][key] = serde_json::Value::from(0);
        }
        for key in [
            "presentationSyncFastPaths",
            "planReuseUnchanged",
            "planReuseSaturated",
            "planReuseMissed",
            "planReuseIneligible",
            "planReuseAudits",
            "planReuseMismatches",
            "frameOccludedRoots",
            "frameOcclusionCacheHits",
            "frameOcclusionCallbacksDeferred",
            "frameOcclusionCertifiedSurfaces",
            "frameOcclusionNativeBlockers",
            "frameOcclusionNativeCoveredSurfaces",
            "frameOcclusionReclassifications",
            "frameOcclusionReplans",
        ] {
            value["resourceEfficiency"][key] = serde_json::Value::from(0);
        }
        value["resourceEfficiency"]["frameOcclusionPolicyEligible"] = false.into();
        for key in [
            "overlayFullFallbacks",
            "overlayRejectionCacheHits",
            "overlayRejectionCacheRecords",
            "overlaySubsetRetries",
            "overlayTestCacheHits",
        ] {
            value["kms"][key] = serde_json::Value::from(0);
        }
        for key in [
            "dispatchTailGuardUs",
            "dispatchDeadlineOverrunUs",
            "dispatchTailGuardIncreases",
            "dispatchTailGuardDecays",
            "dispatchTailGuardCapHits",
        ] {
            value["kms"]["workerTiming"][key] = serde_json::Value::from(0);
        }
        for key in [
            "primaryDispatchBudgetUs",
            "primaryDispatchTailGuardUs",
            "primaryApplyGuardUs",
            "cursorPrepareBudgetUs",
            "cursorDispatchBudgetUs",
            "cursorDispatchTailGuardUs",
            "cursorApplyGuardUs",
            "cursorTotalLeadUs",
            "cursorTargetHits",
            "cursorDispatchMisses",
            "cursorApplyMisses",
            "cursorUnreachableTargets",
            "cursorRecoveryCleanHits",
            "cursorGuardIncreases",
            "cursorGuardDecays",
            "cursorGuardAgeMs",
            "workerEventfdWrites",
            "workerEventfdCoalesced",
            "propertyDeltaOmissions",
            "propertyDeltaInvalidations",
            "cursorSidecarPromotionDeferrals",
            "cursorSidecarsClaimed",
            "cursorSidecarsPromoted",
        ] {
            value["kms"][key] = serde_json::Value::from(0);
        }

        // Repaint diagnostics added independently of the Wayland counters
        // are defaulted on input but serialized explicitly.
        for key in [
            "baseRegionPlanBuilds",
            "baseRegionCacheHits",
            "baseRegionCacheSavedPairs",
            "baseRegionIncrementalReusedRepairs",
            "baseRegionSpatialQueries",
            "baseRegionSpatialIndexBuilds",
            "baseRegionSpatialSkippedCommands",
            "baseRegionSpatialSkippedPairs",
            "drawCommandSurfaceCacheHits",
            "drawCommandSurfaceCacheMisses",
            "drawCommandSurfaceCacheBypasses",
            "drawCommandSurfaceCacheSuspended",
            "blurDependencyCacheHits",
            "blurDependencyCacheMisses",
            "blurDependencyCacheBypasses",
            "blurDependencyCacheAdmissions",
            "checkpointSnapshotBuilds",
            "checkpointSnapshotBypasses",
            "checkpointArenaReusedCommands",
            "checkpointArenaReservedBytes",
        ] {
            value["repaint"][key] = serde_json::Value::from(0);
        }

        let legacy_work = serde_json::from_value::<ResourceEfficiencyPerformanceSnapshot>(
            value["resourceEfficiency"].clone(),
        )
        .unwrap();
        assert_eq!(legacy_work.wayland_dispatch_passes, 0);
        assert_eq!(legacy_work.wayland_empty_dispatch_passes, 0);
        assert_eq!(legacy_work.wayland_backend_flush_calls, 0);
        assert_eq!(legacy_work.wayland_input_flush_coalesced, 0);
        for (key, count) in [
            ("waylandDispatchPasses", 10),
            ("waylandEmptyDispatchPasses", 2),
            ("waylandDispatchedRequests", 64),
            ("waylandClientDispatchAttempts", 120),
            ("waylandClientDispatchProductive", 8),
            ("waylandBackendDispatchCalls", 10),
            ("waylandBackendFlushCalls", 11),
            ("waylandInputFlushCoalesced", 12),
            ("timerSettimeCalls", 4),
            ("timerUnchangedSkips", 18),
            ("inlineRenderFenceSamples", 7),
        ] {
            value["resourceEfficiency"][key] = serde_json::Value::from(count);
        }
        value["resourceEfficiency"]["wallpaperWakeReasonCycles"] = serde_json::json!([7, 9]);
        value["resourceEfficiency"]["idleWallpaperWakeReasonCycles"] = serde_json::json!([3, 4]);
        let snapshot = serde_json::from_value::<PerformanceSnapshot>(value.clone()).unwrap();
        assert_eq!(
            snapshot.resource_efficiency.wayland_backend_dispatch_calls,
            10
        );
        assert_eq!(snapshot.resource_efficiency.wayland_backend_flush_calls, 11);
        assert_eq!(
            snapshot.resource_efficiency.wayland_input_flush_coalesced,
            12
        );
        assert_eq!(
            snapshot.resource_efficiency.wallpaper_wake_reason_cycles,
            [7, 9]
        );
        assert_eq!(
            snapshot
                .resource_efficiency
                .idle_wallpaper_wake_reason_cycles,
            [3, 4]
        );
        assert_eq!(snapshot.resource_efficiency.wayland_dispatch_passes, 10);
        assert_eq!(
            snapshot.resource_efficiency.wayland_empty_dispatch_passes,
            2
        );
        assert_eq!(
            snapshot.buffering.exact_parallel_diagnostics,
            ExactParallelDiagnostics::default()
        );
        let diagnostic_value =
            serde_json::to_value(snapshot.buffering.exact_parallel_diagnostics).unwrap();
        assert!(diagnostic_value.get("renderReady").is_some());
        assert!(diagnostic_value.get("queueReady").is_some());
        assert!(
            diagnostic_value["renderReady"]["window"]
                .get("p50Ns")
                .is_some()
        );
        let mut legacy_buffering = value["buffering"].clone();
        legacy_buffering
            .as_object_mut()
            .expect("buffering is an object")
            .remove("exactParallelDiagnostics");
        let legacy_buffering_snapshot =
            serde_json::from_value::<BufferingPerformanceSnapshot>(legacy_buffering).unwrap();
        assert_eq!(
            legacy_buffering_snapshot.exact_parallel_diagnostics,
            ExactParallelDiagnostics::default()
        );
        value["buffering"]["exactParallelDiagnostics"] = diagnostic_value;
        let mut legacy_value = value.clone();
        legacy_value
            .as_object_mut()
            .expect("snapshot is an object")
            .remove("gpuResidency");
        let legacy_snapshot = serde_json::from_value::<PerformanceSnapshot>(legacy_value).unwrap();
        assert_eq!(
            legacy_snapshot.gpu_residency,
            crate::gpu_residency::GpuResidencySnapshot::default()
        );
        assert_eq!(
            serde_json::to_value(&snapshot.buffering).unwrap(),
            value["buffering"]
        );
        let human = crate::astreactl::output::human(&AstreactlResult::Performance(Box::new(
            snapshot.clone(),
        )));
        assert!(human.contains("O1 estimator/cold wake guard: warm_parallel/true"));
        assert!(human.contains(
            "Exact parallel samples/render/queue/service: 20/3000000/1000000/3500000 ns"
        ));
        assert!(human.contains("KMS worker-submit wake p95: 25000 ns"));
        assert!(human.contains("O1 desired/effective credit: 2/2"));
        assert!(human.contains("Credit release clean/horizon: 9/10"));
        assert_eq!(snapshot.kms_buffer_release.owners, 0);
        value["kmsBufferRelease"] =
            serde_json::to_value(KmsBufferReleaseSnapshot::default()).unwrap();
        assert_eq!(serde_json::to_value(&snapshot).unwrap(), value);
    }

    #[test]
    fn worst_case_window_list_is_bounded_before_response_encoding() {
        let window = WindowSnapshot {
            id: ControlWindowId(1),
            app_id: Some("a".repeat(MAX_CONTROL_NAME_BYTES)),
            title: "😀".repeat(MAX_CONTROL_TITLE_BYTES / 4),
            pid: Some(u32::MAX),
            kind: WindowKindSnapshot::X11,
            mapped: true,
            active: true,
            minimized: false,
            maximized: false,
            fullscreen: false,
            urgent: Some(true),
            skip_taskbar: false,
            workspace: Some("w".repeat(MAX_CONTROL_NAME_BYTES)),
            output: Some("o".repeat(MAX_CONTROL_NAME_BYTES)),
            geometry: Some(GeometrySnapshot {
                x: i32::MAX,
                y: i32::MIN,
                width: u32::MAX,
                height: u32::MAX,
            }),
            focus_serial: Some(u64::MAX),
        };
        let snapshot =
            bounded_window_list(4096, std::iter::repeat_n(window, MAX_CONTROL_WINDOWS + 1))
                .unwrap();
        assert!(snapshot.truncated);
        assert_eq!(snapshot.total, 4096);
        assert!(snapshot.windows.len() < MAX_CONTROL_WINDOWS);
        let result = serde_json::to_value(snapshot).unwrap();
        let response = crate::control::ControlResponse::success(1, result);
        let encoded = crate::control::encode_response(&response).unwrap();
        assert!(encoded.len() < crate::control::MAX_RESPONSE_BYTES);
    }

    #[test]
    fn truncation_preserves_utf8_boundaries() {
        assert_eq!(truncate_utf8("abc", 2), "ab");
        assert_eq!(truncate_utf8("éé", 3), "é");
        assert_eq!(truncate_utf8("😀x", 3), "");
    }

    #[test]
    fn feature_state_names_are_stable_and_exhaustive() {
        let states = [
            (FeatureState::Unavailable, "unavailable"),
            (FeatureState::Configured, "configured"),
            (FeatureState::Available, "available"),
            (FeatureState::Active, "active"),
            (FeatureState::Degraded, "degraded"),
        ];
        for (state, expected) in states {
            assert_eq!(state.as_str(), expected);
        }
    }

    #[test]
    fn output_transaction_wire_states_use_the_shared_snake_case_names() {
        let states = [
            (
                OutputTransactionStateSnapshot::PendingConfirmation,
                "pending_confirmation",
            ),
            (
                OutputTransactionStateSnapshot::PersistencePending,
                "persistence_pending",
            ),
            (OutputTransactionStateSnapshot::RollingBack, "rolling_back"),
            (
                OutputTransactionStateSnapshot::RollbackFailed,
                "rollback_failed",
            ),
        ];
        for (state, expected) in states {
            assert_eq!(serde_json::to_value(state).unwrap(), expected);
        }
    }

    #[test]
    fn exact_parallel_evidence_ceiling_source_round_trips_in_control_snapshots() {
        let diagnostics = ExactParallelDiagnostics {
            render_ready: BranchRiskDiagnostics {
                selected_source: BranchRiskSource::EvidenceCeiling,
                ..BranchRiskDiagnostics::default()
            },
            deferred_ready_to_authority_observed: SampleWindowDiagnostics {
                count: 1,
                p95_ns: 2_000_000,
                ..SampleWindowDiagnostics::default()
            },
            deferred_o1_decomposition_samples: 1,
            deferred_o1_predecessor_pageflip_bind_samples: 1,
            ..ExactParallelDiagnostics::default()
        };

        let encoded = serde_json::to_value(diagnostics).unwrap();
        assert_eq!(encoded["renderReady"]["selectedSource"], "evidence_ceiling");
        assert_eq!(encoded["deferredO1DecompositionSamples"], 1);
        assert_eq!(
            encoded["deferredReadyToAuthorityObserved"]["p95Ns"],
            2_000_000
        );
        assert_eq!(
            serde_json::from_value::<ExactParallelDiagnostics>(encoded).unwrap(),
            diagnostics
        );
    }

    #[test]
    fn presentation_cursor_policy_distinguishes_unsupported_from_disabled() {
        let legacy = serde_json::json!({
            "tripleBuffering": "auto", "bufferingMode": "double",
            "kmsWorker": "auto", "kmsWorkerTransport": "worker",
            "heldCommits": "adaptive", "creditGrant": "sustained",
            "renderStart": "immediate", "resizeConfigure": "lead",
            "resizeVisual": "client"
        });
        let snapshot: PresentationPolicySnapshot = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(snapshot.pre_ready_cursor_bypass, None);
        assert_eq!(snapshot.reactive_cursor_latch, None);
        assert_eq!(serde_json::to_value(snapshot).unwrap(), legacy);
        let mut supported = legacy;
        supported["preReadyCursorBypass"] = serde_json::json!(false);
        supported["reactiveCursorLatch"] = serde_json::json!(true);
        let snapshot: PresentationPolicySnapshot = serde_json::from_value(supported.clone()).unwrap();
        assert_eq!(snapshot.pre_ready_cursor_bypass, Some(false));
        assert_eq!(snapshot.reactive_cursor_latch, Some(true));
        assert_eq!(serde_json::to_value(snapshot).unwrap(), supported);
    }

    #[test]
    fn exact_parallel_deferred_o1_diagnostics_have_serde_defaults() {
        let diagnostics = ExactParallelDiagnostics::default();
        let encoded = serde_json::to_value(diagnostics).unwrap();

        assert_eq!(encoded["deferredReadyToAuthorityObserved"]["count"], 0);
        assert_eq!(encoded["deferredAuthorityToBindCommitted"]["count"], 0);
        assert_eq!(encoded["deferredBindCommittedToWorkerQueue"]["count"], 0);

        let mut legacy = encoded;
        let object = legacy.as_object_mut().unwrap();
        object.remove("deferredReadyToAuthorityObserved");
        object.remove("deferredAuthorityToBindCommitted");
        object.remove("deferredBindCommittedToWorkerQueue");
        object.remove("deferredO1DecompositionSamples");
        object.remove("deferredO1PredecessorPageflipBindSamples");
        object.remove("deferredO1RenderCompletionBindSamples");
        object.remove("deferredO1DecompositionInvalidSamples");
        object.remove("deferredO1BindingTimestampUnavailableSamples");
        assert_eq!(
            serde_json::from_value::<ExactParallelDiagnostics>(legacy).unwrap(),
            diagnostics
        );
    }
}
