use crate::astrea_shell_control::server::{astrea_launch_request_v1, astrea_native_wallpaper_v1};
use crate::astrea_shortcuts::server::astrea_shortcut_v1;
use crate::render_backend::buffer::{
    BufferId, BufferIdAllocator, BufferIdentity, BufferSize, DmabufBufferHandle,
    DmabufPlane as RenderDmabufPlane, DmabufPlaneDescriptor, DrmFormat, DrmModifier,
};
use crate::render_backend::egl_gles::EglGlesDmabufFeedback;
use crate::syncobj::DrmSyncobjDevice;
use crate::wayland_drm::server::wl_drm;
use crate::wm::layout::{LayoutGeneration, TiledLayoutManager};
use crate::wm::{WorkspaceLocation, WorkspaceManager};
use crate::xwayland::{X11WindowHandle, XwaylandGeneration};
pub use clipboard_bridge::{
    ClipboardBridge, ClipboardBridgeError, ClipboardBridgeEvent, HostClipboardOfferId,
    NoopClipboardBridge,
};
use gpu_protocol_capabilities::GpuProtocolCapabilities;
// Compositor state maps are keyed by compositor-allocated ids; SipHash's
// HashDoS resistance buys nothing and showed up at ~10% of main-thread time.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
pub use screen_capture::{AstreaScreenCapturePending, ScreenCaptureRequest};
pub use screencopy::ScreencopyPending;
use std::{
    cell::Cell,
    collections::{BTreeMap, VecDeque},
    fs::File,
    io,
    os::fd::{AsFd, OwnedFd},
    sync::{Arc, Mutex},
    time::Instant,
};
use wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
    ext_data_control_source_v1,
};
use wayland_protocols::ext::session_lock::v1::server::ext_session_lock_surface_v1;
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_buffer_params_v1, zwp_linux_dmabuf_feedback_v1, zwp_linux_dmabuf_v1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1, wp_linux_drm_syncobj_surface_v1,
    wp_linux_drm_syncobj_timeline_v1,
};
use wayland_protocols::wp::{
    commit_timing::v1::server::{wp_commit_timer_v1, wp_commit_timing_manager_v1},
    content_type::v1::server::{wp_content_type_manager_v1, wp_content_type_v1},
    fifo::v1::server::{wp_fifo_manager_v1, wp_fifo_v1},
    fractional_scale::v1::server::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1},
    idle_inhibit::zv1::server::{zwp_idle_inhibit_manager_v1, zwp_idle_inhibitor_v1},
    pointer_constraints::zv1::server::{
        zwp_confined_pointer_v1, zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
    },
    pointer_warp::v1::server::wp_pointer_warp_v1,
    presentation_time::server::{wp_presentation, wp_presentation_feedback},
    primary_selection::zv1::server::{
        zwp_primary_selection_device_manager_v1, zwp_primary_selection_device_v1,
        zwp_primary_selection_offer_v1, zwp_primary_selection_source_v1,
    },
    relative_pointer::zv1::server::{zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1},
    tearing_control::v1::server::{wp_tearing_control_manager_v1, wp_tearing_control_v1},
    viewporter::server::{wp_viewport, wp_viewporter},
};
use wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_v1;
use wayland_protocols::xdg::{
    activation::v1::server::{xdg_activation_token_v1, xdg_activation_v1},
    decoration::zv1::server::{zxdg_decoration_manager_v1, zxdg_toplevel_decoration_v1},
    shell::server::{xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base},
};
use wayland_protocols_wlr::layer_shell::v1::server::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager,
        wl_data_offer, wl_data_source, wl_keyboard, wl_output, wl_pointer, wl_region, wl_seat,
        wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
pub use agent_input::AgentWindowImage;
pub use agent_pointer::AGENT_POINTER_SURFACE_ID;
pub use window_preview::{
    FULL_FRAME_UV, WindowPreviewImage, WindowPreviewSource, WindowPreviewTarget,
};
mod agent_control;
mod agent_input;
mod agent_pointer;
mod astrea_shell_capability;
pub mod blur_assignment;
pub mod login_handoff;
mod clipboard_bridge;
mod color;
mod color_representation;
mod commit_debug;
mod decoration;
mod desktop_window;
mod direct_scanout;
mod direct_scanout_doctor;
mod dmabuf;
mod effect_backdrop_reuse;
mod effects;
mod explicit_sync;
mod frame_batch;
mod login_reveal;
mod fullscreen;
pub(crate) mod geometry;
pub mod gpu_protocol_capabilities;
mod idle;
mod input;
mod interaction;
pub(crate) mod keyboard;
mod layer_shell;
mod lifecycle_compatibility;
mod output;
pub(crate) use output::OUTPUT_NAME;
pub use output::OutputRefreshRate;
mod overlay_promotion;
pub(crate) mod pacing;
mod plan;
mod popup;
mod presentation;
mod presentation_coverage;
mod presentation_modes;
mod presented_frame;
mod protocol_error_trace;
mod protocols;
mod surface_pipeline_trace;
pub(crate) use protocols::cursor_shape::ProtocolCursorShape;
mod ext_foreign_toplevel;
mod idle_notify;
mod image_copy_capture;
mod pointer_gestures;
mod render;
mod rouse;
mod runtime_files;
mod scene;
mod screen_capture;
mod screencopy;
pub(in crate::compositor) mod security_context;
mod selection;
mod server;
mod server_backend;
mod server_error;
mod server_frames;
mod server_interaction;
mod semantic_motion;
pub use semantic_motion::{SemanticMotionDomain, SemanticMotionRegion};
mod server_toplevel;
mod server_xwayland_events;
mod session_lock;
pub use session_lock::CaptureTicket;
mod shm;
mod single_pixel_buffer;
mod state_data;
mod state_data_presentation;
mod subsurface;
mod surface;
mod surface_pacing_data;
pub(in crate::compositor) mod text_input;
mod toplevel_actions;
mod toplevel_collection;
mod toplevel_icon;
mod toplevel_publication;
mod toplevel_publication_state;
mod window_backend;
mod window_preview;
mod wlr_foreign_toplevel;
mod x11_geometry_policy;
mod xdg_foreign;
mod xdg_toplevel_drag;
pub use effect_backdrop_reuse::EffectBackdropReuse;
mod window_state;
mod workspace_protocol;
pub(crate) use crate::core::{OutputId, OutputIdAllocator};
pub use crate::core::{SceneNodeId, WindowId};
use commit_debug::*;
pub(in crate::compositor) use desktop_window::X11GeometryAuthoritySource;
pub use desktop_window::{
    DesktopStackLayer, DesktopWindowKind, WindowConstraints, WindowMetadata, X11DesktopRole,
    X11PlacementPolicy,
};
#[allow(unused_imports)]
pub(crate) use desktop_window::{
    DesktopWindow, DesktopWindowError, WindowBackend, WindowRelationships, XdgWindowHandle,
    classify_x11_role, x11_placement_policy,
};
pub use dmabuf::{
    DirectScanoutFeedbackCapabilities, DirectScanoutFormatCapability, DmabufFeedbackDoctorState,
    DmabufKmsPreferredState,
};
use dmabuf::{
    DmabufBufferData, DmabufFeedbackBinding, DmabufFeedbackData, DmabufFeedbackResourceData,
    DmabufFeedbackScope, DmabufFeedbackSnapshot, DmabufParamsData,
    LEGACY_DMABUF_MAIN_DEVICE_EXECUTABLES, LiveDmabufFeedbackResource, PendingDmabufPlane,
    executable_matches, send_dmabuf_feedback_resource, send_dmabuf_format_modifiers,
    send_wl_drm_capabilities,
};
#[doc(hidden)]
pub use explicit_sync::{
    AcquireCommitId, AcquireWatchCancelReason, AcquireWatchChange, AcquireWatchRequest,
    ExplicitSyncPoint,
};
use explicit_sync::{
    AcquireCommitIdAllocator, CapturedExplicitSyncState, PendingAcquireState,
    PendingPresentationFeedback, RequestedPresentationFeedback,
    SYNCOBJ_MANAGER_ERROR_INVALID_TIMELINE, SYNCOBJ_MANAGER_ERROR_SURFACE_EXISTS,
    SYNCOBJ_SURFACE_ERROR_CONFLICTING_POINTS, SYNCOBJ_SURFACE_ERROR_NO_ACQUIRE_POINT,
    SYNCOBJ_SURFACE_ERROR_NO_BUFFER, SYNCOBJ_SURFACE_ERROR_NO_RELEASE_POINT,
    SYNCOBJ_SURFACE_ERROR_NO_SURFACE, SYNCOBJ_SURFACE_ERROR_UNSUPPORTED_BUFFER,
    SyncobjSurfaceState, SyncobjTimelineData,
};
pub(crate) use frame_batch::FrameCallbackSettlement;
pub use frame_batch::{
    BufferReleaseMetrics, CompositorFrameBatchId, DmabufGpuReleaseLeaseId,
    ExplicitReleaseSignalRetryResult, FrameCallbackAdmission, FrameCallbackMetrics,
    FrameCallbackTimingEvidence, PresentationFeedbackBatchId,
};
pub(crate) use frame_batch::{
    CompositorFrameBatch, DmabufGpuReleaseLease, PresentationFeedbackBatch,
};
pub use geometry::{
    SurfaceBufferMapping, SurfaceGeometryRect, SurfaceMappingError, SurfaceUvQuad,
    transform_buffer_pixel, transformed_buffer_size,
};
pub(crate) use scene::*;
pub use state_data::ShmBufferLifetimeMetrics;
pub use state_data::ViewportSourceRect;
pub(in crate::compositor) use state_data::{
    CurrentSurfaceBuffer, DmabufReleaseObligation, SurfaceBufferReleaseOutcome,
};
#[allow(unused_imports)]
pub(in crate::compositor) use toplevel_publication::*;
use workspace_protocol::WorkspaceProtocolState;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalCallbackDisposition {
    Presented,
    NoVisualChange,
    Retryable,
    Superseded,
    Cancelled,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalCallbackOwnership {
    None,
    Resolved {
        completed: usize,
    },
    Transferred {
        owner: CompositorFrameBatchId,
        callbacks: usize,
    },
    Cancelled {
        callbacks: usize,
    },
    Leaked {
        owner: CompositorFrameBatchId,
        unresolved: usize,
        reason: TerminalCallbackLeakReason,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalCallbackLeakReason {
    MissingBatch,
    CountMismatch,
    UnresolvedAtTerminal,
    MissingTransferTarget,
}
pub use decoration::raster::DecorationRasterAsset;
pub use decoration::render_plan::DecorationRenderPrimitive;
use decoration::theme::DecorationThemeSnapshot;
use decoration::types::DecorationButtonKind;
pub use decoration::types::DecorationRect;
pub use direct_scanout::DirectScanoutProbeCandidate;
pub use direct_scanout::DirectScanoutSceneBlockers;
#[cfg(test)]
pub(crate) use direct_scanout::direct_scanout_scene_rejection_for_effects;
pub use direct_scanout::{
    DirectScanoutEffectAnalysis, DirectScanoutEffectDisposition, DirectScanoutEffectDoctorDetails,
    DirectScanoutEffectInstanceAnalysis, DirectScanoutSceneCandidate, DirectScanoutSceneRejection,
    PendingDirectPreparation, PendingDirectReservation, direct_geometry_enabled,
};
pub(crate) use effects::ProtocolSurfaceEffectBinding;
pub use effects::{
    EffectAnchor, EffectAnchorScope, EffectFrameDemandSnapshot, EffectSceneOrder,
    EffectSceneSummary, FrameEffectSceneInput, ResolvedEffectInstance, ResolvedEffectScene,
    SharedBackdropPoint,
};
pub(crate) use effects::{SurfaceEffectBindingKey, SurfaceEffectBindingOwners, SurfaceEffectSlot};
pub use fullscreen::{
    FullscreenAboveFullscreenReason, FullscreenCompositionMode, FullscreenCompositionPlan,
    FullscreenCulledRootReason, FullscreenPresentationEligibility, FullscreenPresentationRejection,
    FullscreenPresentationState, FullscreenRenderPlanMetrics, FullscreenRootClassification,
};
pub use idle::{IdleManager, IdleState};
pub use input::{
    CursorRevealAuthority, OutputPosition, OutputRect, OutputRegion, PointerAxisComponent,
    PointerAxisFrame, PointerAxisSource, PointerConstraintBackendId,
    PointerConstraintBackendRequest, PointerConstraintMode,
    PointerConstraintRegionResolutionTiming, PointerConstraintTransitionSnapshot,
    PointerGestureEvent, PointerMotionSample, PointerRestoreDecision, PointerWarpOrigin,
    RelativePointerMotion, ResolvedPointerConstraintBackendRequest,
};
use input::{
    InputSerial, InputSerialKind, PointerConstraintLifetime, send_pointer_frame_if_supported,
    wayland_event_time, wayland_event_time_from_usec,
};
pub use interaction::X11MoveResizeBeginResult;
use interaction::{
    InteractionCursorOverride, InteractionCursorShape, PendingFloatingResize, PendingNormalRestore,
    PendingNormalRestorePolicy, PendingResizeConfigure, PointerPress, PointerTarget,
    ResizeAckDecision, ResizeCommitSnapshot, ResizeConfigureFlow, ResizeConfigureLead, ResizeEdges,
    RootSurfaceHit, WindowFrameHit, WindowInteraction, WindowInteractionEndReason,
    WindowInteractionSource, interactive_resize_geometry, resize_drag_threshold_reached,
    resize_edges_for_window_point, resize_edges_from_xdg, window_frame_action_for_local_point,
};
pub use interaction::{
    InteractionUpdateOutcome, ResizeInteractionId, TriggerReleaseDelivery,
    WindowInteractionButtonRelease, WindowInteractionDebugSnapshot, WindowInteractionId,
    WindowInteractionKind, WindowInteractionReleaseContext, WindowInteractionReleaseDebugRecord,
    WindowInteractionReleaseMetrics,
};
pub use interaction::{
    resize_configure_lead_enabled, resize_visual_client_led, set_resize_configure_lead_enabled,
    set_resize_visual_client_led,
};
pub use keyboard::{
    KeyboardBindingModifierMask, KeyboardBindingSymbol, KeyboardBindingTranslation, KeyboardConfig,
    KeyboardConfigurationPreparation, KeyboardLeds,
};
use keyboard::{KeyboardSerializedState, KeyboardStateHandle};
pub use overlay_promotion::{OverlayPromotionCandidate, OverlayPromotionRejection};
pub use presentation_coverage::{
    PresentationCoverageAnalysis, PresentationCoverageApplicationGroup,
    PresentationCoverageContent, PresentationCoverageContentKind, PresentationCoverageOpacity,
    PresentationCoverageSurface,
};
pub use state::DirectScanoutSceneAnalysis;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyboardLayoutControlError {
    Unavailable(&'static str),
    InvalidIndex { index: u32, count: u32 },
    Internal(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyboardConfigurationControlError {
    Unavailable(&'static str),
    InvalidArgument(String),
    Busy,
    Internal(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyboardLayoutMutation {
    pub(crate) snapshot: crate::control_snapshots::KeyboardLayoutSnapshot,
    pub(crate) changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardConfigurationMutation {
    pub snapshot: crate::control_snapshots::KeyboardConfigurationSnapshot,
    pub keymap_changed: bool,
    pub repeat_changed: bool,
    pub modifiers_changed: bool,
}
pub use crate::presentation_animation::{
    AnimationCurve, AnimationTime, EasingCurve, NativeFramePresentationTargets,
    PresentationAnimationMetrics, PresentationAnimator, PresentationDamageRect,
    PresentationFrameSnapshot, PresentationGeometryTransform, PresentationGroupTransform,
    PresentationRect, PresentationSampleTimeSource, PresentationSceneSample,
    PresentationTransition, PresentationVelocity, PresentationWindowSample,
    PresentationWindowTarget, PresentedWindowGeometry, SpringSpec, TransitionId,
    presentation_damage,
};
pub use crate::presentation_animation_policy::{
    PresentationAnimationKind, PresentationAnimationPolicy, PresentationAnimationStyle,
    presentation_animation_style_from_env,
};
pub use decoration::render_plan::clipped_decoration_text_geometry;
use layer_shell::{Layer, LayerSurfaceRole};
use lifecycle_compatibility::{
    LifecycleCompatibilityAction, LifecycleCompatibilityTrace, LifecycleCompatibilityViolation,
};
use output::{
    LogicalOutput, OutputScale, OutputSize, send_output_description, send_output_done_if_supported,
    send_output_mode, send_output_scale,
};
use pacing::*;
pub use plan::*;
use popup::{
    CommittedExplicitXdgWindowGeometry, EffectiveXdgWindowGeometry,
    EffectiveXdgWindowGeometrySource, PendingXdgGeometryPublication, PopupAnchorRect,
    PopupConstraintAdjustment, PopupEdges, PopupRect, XdgPositionerState, XdgWindowGeometry,
};
pub use presentation::{
    FramePresentation, PresentationClock, PresentationKind, PresentationTimestamp,
};
pub use presentation_modes::*;
use protocol_error_trace::{
    ProtocolErrorCategory, ProtocolErrorInterface, ProtocolErrorRecord, ProtocolErrorTrace,
    protocol_error_timestamp_ns,
};
pub use render::{
    BufferAge, DecorationRenderInstance, DecorationSceneSnapshot, DesktopComposeRequest,
    DesktopFrameCopyKind, DesktopSceneRebuildKind, DesktopSceneRenderer, DesktopVisualState,
    FrozenLifecycleRenderLayout, OUTPUT_BACKGROUND, RenderSceneElement, RenderSceneElementId,
    RenderSceneElementKind, ServerFrameColor, SpecialWorkspaceDim, SurfaceRenderPlan,
    SurfaceRenderSpaceAssignment, SurfaceTargetRect, SurfaceVisualAperture, VisualGroupId,
    VisualStackGroup, WindowVisualGroup, compose_output, cursor_damage_rect, output_scale_key,
    render_scene_elements_for_surfaces, scale_desktop_visual_state, scale_logical_coordinate,
    scale_logical_extent, server_frame_rects_by_surface, server_frame_rects_for_surface,
    shared_visual_stack_groups, surface_origin, surface_origins, surface_render_plan,
    surface_render_plan_with_clip, surface_render_plans_with_aperture,
    surface_render_space_assignments, visual_stack_groups, window_visual_stack_order,
    xwayland_visual_backing_target,
};
use runtime_files::{compositor_debug_surface_logging_enabled, unique_runtime_file_path};
pub use runtime_files::{resize_debug_log, resize_debug_logging_enabled};
pub use selection::*;
pub use server::MaterialProgramSetError;
pub use server::MaterialSetError;
pub use server::{
    OwnCompositorServer, PointerInputMetricsSnapshot, WaylandDispatchWorkSnapshot,
    XwaylandClientIdentity,
};
pub use server_error::CompositorError;
use shm::{
    ShmBufferData, ShmPoolData, WL_SHM_FORMAT_ABGR8888, WL_SHM_FORMAT_ABGR2101010,
    WL_SHM_FORMAT_ARGB2101010, WL_SHM_FORMAT_XBGR8888, WL_SHM_FORMAT_XBGR2101010,
    WL_SHM_FORMAT_XRGB2101010, shm_format_descriptor,
};
use state::ActiveSurfacePresentationCommit;
pub(crate) use state::OverrideRedirectStackSnapshotResult;
pub use state::PresentationRetainedVisualPayloadId;
use state::surface_transactions::*;
pub use state::{
    AstreaShortcutPhase, CommitTimingClockMappingMetadata, CommitTimingClockSample,
    CommitTimingConstraint, CommitTimingPlanningCandidate, CommitTimingReadiness,
    CommitTimingSchedulerDeadline, SurfacePacingMetrics, SurfaceTreeTransactionId,
    XwaylandSceneBatchError, XwaylandSceneBatchToken, XwaylandSceneMetricsSnapshot,
};
use state_data::*;
use subsurface::{
    CacheAdmissionFailure, CacheCommitOutcome, CachedSubsurfaceCommit,
    CapturedPointerConstraintSurfaceState, CapturedSurfaceCommitContext,
    PointerConstraintLifecycleCommit, PointerConstraintRegionCommit, SubsurfaceSyncMode,
};
pub use surface::{
    DamageSince, RenderableSurface, RenderableSurfaceDamage, RootPlacementMode,
    SurfaceCommitCounter, SurfaceCommitSequence, SurfaceDamageJournal, SurfaceDamageRect,
    SurfaceOpaqueRect, SurfaceOpaqueRegion, SurfacePlacement, SurfaceRenderBackend,
    SurfaceResourceSyncState,
};
pub use surface_pipeline_trace::SurfacePipelineEvent;
use surface_pipeline_trace::{SurfacePipelineRejectionReason, SurfacePipelineTrace};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCallbackTime(u32);
impl FrameCallbackTime {
    pub const fn new(milliseconds: u32) -> Self {
        Self(milliseconds)
    }
    pub const fn milliseconds(self) -> u32 {
        self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolOnlyCompletion {
    Completed { callback_count: usize },
    NoCallbacks,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XwaylandSurfaceCommitObserved {
    pub generation: XwaylandGeneration,
    pub surface_id: u32,
    pub association_serial: std::num::NonZeroU64,
    pub commit_sequence: SurfaceCommitSequence,
    pub buffer_id: Option<BufferId>,
    pub buffer_size: Option<BufferSize>,
}
use window_state::{
    NormalRestoreTarget, ToplevelConfigureSize, ToplevelMode, WindowGeometry, WindowState,
    xdg_toplevel_state_bytes,
};
const MIN_WINDOW_WIDTH: u32 = 160;
const MIN_WINDOW_HEIGHT: u32 = 120;
const WL_SEAT_NAME_SINCE: u32 = 2;
#[cfg(test)]
const DRM_FORMAT_ARGB8888: u32 = DrmFormat::ARGB8888_FOURCC;
#[cfg(test)]
const DRM_FORMAT_MOD_LINEAR: u64 = DrmModifier::LINEAR.0;
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResizeFlowMetrics {
    pub configures_requested: u64,
    pub configures_sent: u64,
    pub geometries_coalesced: u64,
    pub acks_matched: u64,
    pub acks_stale: u64,
    pub acks_unknown: u64,
    pub resize_acks_replaced_uncaptured: u64,
    pub resize_acks_preserved_while_captures_pending: u64,
    pub commits_captured: u64,
    pub resize_captures_pending: usize,
    pub resize_captures_pending_peak: usize,
    pub resize_captures_completed: u64,
    pub resize_captures_released: u64,
    pub resize_configure_capacity_blocked: u64,
    pub resize_xdg_geometry_rejected_as_content_size: u64,
    pub commits_delayed_by_explicit_sync: u64,
    pub preview_activations: u64,
    pub preview_completions: u64,
    pub resize_interactions_started: u64,
    pub rapid_reresize_interactions: u64,
    pub obsolete_finals_discarded: u64,
    pub obsolete_queued_targets_discarded: u64,
    pub obsolete_in_flight_configures_discarded: u64,
    pub stale_interaction_commits_applied: u64,
    pub stale_commits_preserved_preview: u64,
    pub preview_ownership_transfers: u64,
    pub final_configures_sent: u64,
    pub resize_interactions_completed: u64,
    pub resize_interactions_canceled: u64,
    pub visual_geometry_resize_starts: u64,
    pub raw_pointer_move_updates: u64,
    pub pending_move_updates_replaced: u64,
    pub interactive_visual_work_queued_edges: u64,
    pub interactive_input_cycles_while_pending: u64,
    pub interactive_scheduler_decisions_while_pending: u64,
    pub interactive_render_admissions: u64,
    pub interactive_render_ahead_admissions: u64,
    pub interactive_non_render_admission_attempts: u64,
    pub move_updates_applied: u64,
    pub move_updates_skipped_unchanged: u64,
    pub raw_pointer_resize_updates: u64,
    pub pending_resize_updates_replaced: u64,
    pub resize_updates_applied: u64,
    pub resize_updates_skipped_unchanged: u64,
    pub floating_geometry_frame_flushes: u64,
    pub floating_geometry_terminal_flushes: u64,
    pub floating_geometry_stale_drops: u64,
    pub duplicate_configure_sizes_skipped: u64,
    pub maximum_retained_configures: usize,
    pub max_preview_age_ms: u64,
    pub max_in_flight_configures: usize,
    /// Compatibility metric name; live counts now come only from SurfaceTree acquire dependencies.
    pub max_pending_explicit_sync_commits: usize,
    pub surface_content_publishes: u64,
    pub surface_content_stale_rejections: u64,
    /// Compatibility tombstone for the removed standalone explicit-sync queue.
    pub surface_pending_attachments_superseded: u64,
    /// Compatibility tombstone for the removed standalone explicit-sync queue.
    pub surface_cross_queue_supersessions: u64,
    pub surface_publication_sequence_regressions: u64,
    pub surface_sampling_exact: u64,
    pub surface_sampling_scaled: u64,
    pub x11_moveresize_began: u64,
    pub x11_moveresize_no_pressed_button: u64,
    pub x11_moveresize_button_mismatch: u64,
    pub x11_moveresize_stale_request: u64,
    pub tiled_resize_interactions_started: u64,
    pub tiled_resize_raw_updates: u64,
    pub tiled_resize_pending_replaced: u64,
    pub tiled_resize_frame_flushes: u64,
    pub tiled_resize_ratio_clamps: u64,
    pub tiled_resize_unchanged_flushes: u64,
    pub tiled_resize_frame_snapshot_windows: u64,
    pub tiled_resize_frame_node_visits: u64,
    pub tiled_constraint_reflows: u64,
    pub tiled_constraint_auto_floats: u64,
    pub tiled_migration_fallbacks: u64,
    pub tiled_work_area_reflows: u64,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SubsurfaceTransactionMetrics {
    pub synchronized_child_commits_cached: u64,
    pub cached_commits_appended: u64,
    pub cached_commits_merged: u64,
    pub cached_commits_rejected: u64,
    pub cache_per_surface_limit_hits: u64,
    pub cache_per_client_limit_hits: u64,
    pub cache_global_limit_hits: u64,
    pub tree_transactions_prepared: u64,
    pub tree_transactions_published: u64,
    pub tree_transactions_waiting_on_acquire: u64,
    pub tree_transactions_superseded: u64,
    /// Historical name; counts SurfaceTree per-root transaction capacity pressure.
    pub explicit_sync_queue_overflow: u64,
    pub all_ready_queue_pressure: u64,
    pub bufferless_tree_commits_merged: u64,
    pub metadata_only_nodes_merged: u64,
    pub attachments_replaced: u64,
    pub explicit_detaches: u64,
    pub acquire_dependencies_preserved: u64,
    pub acquire_dependencies_replaced: u64,
    pub ready_transactions_preserved_from_newer_unready: u64,
    pub ready_transactions_preserved_from_newer_ready: u64,
    pub unready_progress_anchors_preserved_from_newer_unready: u64,
    pub callbacks_merged: u64,
    pub feedbacks_merged: u64,
    pub resize_snapshots_preserved: u64,
    pub resize_snapshots_replaced: u64,
    pub root_wide_supersessions: u64,
    pub waiting_transactions_published: u64,
    pub maximum_ready_slots_per_root: usize,
    pub maximum_waiting_slots_per_root: usize,
    /// Historical name; records the maximum SurfaceTree transaction slots per root.
    pub maximum_explicit_sync_queue_depth: usize,
    pub maximum_cached_nodes: usize,
    pub current_cached_entries: usize,
    pub maximum_cached_entries: usize,
    pub maximum_cached_entries_per_surface: usize,
    pub maximum_cached_entries_per_client: usize,
    pub current_cached_obligations: usize,
    pub maximum_cached_obligations: usize,
    pub maximum_cached_obligations_per_surface: usize,
    pub maximum_cached_obligations_per_client: usize,
    pub maximum_tree_depth: usize,
    pub maximum_transaction_wait_ms: u64,
    pub synchronized_child_immediate_publish_attempts: u64,
    pub surface_tree_publications: u64,
    pub surface_tree_stale_rejections: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToplevelVisualGeometry {
    placement: SurfacePlacement,
    width: u32,
    height: u32,
    active_resize: Option<ResizeInteractionId>,
    mode_transition: bool,
    xdg_mode_transition_fence: Option<XdgModeTransitionResponseFence>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct XdgModeTransitionResponseFence {
    configure_serial: u32,
    ack_commit_sequence_floor: Option<SurfaceCommitSequence>,
}
impl ToplevelVisualGeometry {
    const fn window_geometry(self) -> WindowGeometry {
        WindowGeometry::new(self.placement, self.width, self.height)
    }
}
#[derive(Debug, Clone, Copy)]
struct ActiveToplevelResize {
    interaction_id: ResizeInteractionId,
    flow_sequence: u64,
    edges: ResizeEdges,
    activated_at: Instant,
    superseded_by_move: bool,
}
#[derive(Debug, Default, Clone, Copy)]
struct XdgConfigureSerialState {
    latest_sent: u32,
    latest_acked: u32,
    // Last toplevel configure payload, kept so focus changes can resend it
    // with only the activated state flipped.
    latest_size: Option<(u32, u32)>,
    latest_states: [Option<xdg_toplevel::State>; 3],
    latest_activated: bool,
    latest_suspended: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameOcclusionKey {
    visibility_epoch: u64,
    presentation_signature: u64,
    eligible: bool,
    capture: bool,
    focused_window: Option<WindowId>,
    resize_root: Option<u32>,
    certificate: Option<std::sync::Arc<[u32]>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum RenderGenerationCause {
    #[default]
    Initial,
    SurfaceCommit,
    SurfaceDamage,
    SurfaceUnmap,
    SurfacePlacement,
    WindowMove,
    WindowResize,
    WindowMode,
    LayoutReflow,
    WindowMinimize,
    WindowRestore,
    WindowStack,
    WorkspaceSwitch,
    WorkspaceOverview,
    WorkspaceMove,
    OutputChange,
    CursorCommit,
    CursorMotion,
    CursorState,
    WindowDecoration,
    EffectBinding,
}
impl RenderGenerationCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::SurfaceCommit => "surface_commit",
            Self::SurfaceDamage => "surface_damage",
            Self::SurfaceUnmap => "surface_unmap",
            Self::SurfacePlacement => "surface_placement",
            Self::WindowMove => "window_move",
            Self::WindowResize => "window_resize",
            Self::WindowMode => "window_mode",
            Self::LayoutReflow => "layout_reflow",
            Self::WindowMinimize => "window_minimize",
            Self::WindowRestore => "window_restore",
            Self::WindowStack => "window_stack",
            Self::WorkspaceSwitch => "workspace_switch",
            Self::WorkspaceOverview => "workspace_overview",
            Self::WorkspaceMove => "workspace_move",
            Self::OutputChange => "output_change",
            Self::CursorCommit => "cursor_commit",
            Self::CursorMotion => "cursor_motion",
            Self::CursorState => "cursor_state",
            Self::WindowDecoration => "window_decoration",
            Self::EffectBinding => "effect_binding",
        }
    }
    pub const fn uses_surface_damage(self) -> bool {
        matches!(self, Self::SurfaceCommit | Self::SurfaceDamage)
    }
}
#[derive(Debug, Clone, Copy)]
pub struct ClientCursorRenderState<'a> {
    pub surface: &'a RenderableSurface,
    pub scene_node_id: SceneNodeId,
    pub logical_x: i32,
    pub logical_y: i32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
}

/// The seat's exclusive presentation authority, before output/backend policy.
/// Surface identity and hotspot are borrowed from the same resolved state.
#[derive(Debug, Clone, Copy)]
pub enum CursorPresentation<'a> {
    Hidden,
    Theme(crate::cursor_theme::CompositorCursorShape),
    Magnifier,
    InteractionOverride(crate::cursor_theme::CompositorCursorShape),
    WaylandDnd(u32),
    ClientSurface(ClientCursorRenderState<'a>),
    ClientShape(u32),
}

#[doc(hidden)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceLocalityMetrics {
    pub global_renderable_index_rebuilds: u64,
    pub global_indexed_lookups: u64,
    pub content_indexed_lookups: u64,
    pub presentation_sampled_entries: u64,
    pub presentation_journal_lookups: u64,
    pub presentation_settlement_entries: u64,
    pub presentation_settlement_journal_lookups: u64,
    pub presentation_global_scans: u64,
    pub damage_authoritative_empty: u64,
    pub damage_history_lost_repairs: u64,
    pub surface_damage_settlement_presented: u64,
    pub surface_damage_settlement_no_visual_change: u64,
    pub xwayland_content_replacements: u64,
    pub xwayland_topology_reorders: u64,
    pub xwayland_full_visual_reassignments: u64,
    pub cursor_surface_samples_software: u64,
    pub cursor_surface_samples_hardware: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(in crate::compositor) enum SurfaceTeardownReason {
    ExplicitDestroy,
    ClientDisconnected,
    ProtocolError,
    RoleDestroyed,
    CompositorShutdown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct SurfaceTeardownResult {
    pub removed_resource: bool,
    pub removed_renderables: usize,
}
/// Independent worker-visible validity token for each logical output.
#[derive(Debug, Default)]
struct VrrOwnerEpochs {
    epochs: std::cell::RefCell<HashMap<OutputId, std::sync::Arc<std::sync::atomic::AtomicU64>>>,
}

#[derive(Debug, Default)]
pub struct CompositorState {
    native_output_id: Option<OutputId>,
    output_id_allocator: OutputIdAllocator,
    logical_output_ids: HashSet<OutputId>,
    // One advertised wl_output global per logical output; withdrawal removes it.
    output_globals: HashMap<OutputId, GlobalId>,
    // Layout description of every logical output. The native output's entry
    // mirrors the scalar `output_*` fields below, which remain the single-head
    // view read by layout and rendering until those become per output.
    logical_outputs: BTreeMap<OutputId, LogicalOutput>,
    pub accepted_clients: usize,
    pub xdg_toplevels: usize,
    pub xdg_popups: usize,
    pub last_app_id: Option<String>,
    pub renderable_surfaces: Vec<RenderableSurface>,
    renderable_surface_indices: HashMap<u32, usize>,
    locality_metrics: Cell<SurfaceLocalityMetrics>,
    active_scene_view: ActiveSceneView,
    scene_registry: CanonicalSceneRegistry,
    presentation_animator: PresentationAnimator,
    window_open_presentation_ownership: HashMap<u32, state::WindowOpenPresentationOwnership>,
    #[allow(dead_code)]
    presentation_animation_policy: PresentationAnimationPolicy,
    pub(in crate::compositor) animation_control: crate::animation_control::AnimationControlState,
    pub(in crate::compositor) material_control: crate::material::MaterialControlState,
    pub(in crate::compositor) material_runtime_capabilities: crate::material::MaterialCapabilities,
    pub(in crate::compositor) material_program_control:
        crate::material_program::MaterialProgramControlState,
    pub(in crate::compositor) material_program_parameter_control:
        crate::material_program::MaterialProgramParameterControlState,
    pub(in crate::compositor) material_program_rendering_available: bool,
    window_lifecycle_animator: crate::window_lifecycle_animation::WindowLifecycleAnimator,
    lifecycle_render_diagnostic_events: HashSet<(
        crate::presentation_animation::PresentationRetainedVisualIdentity,
        crate::compositor::PresentationRetainedVisualPayloadId,
        LifecycleRenderTerminalEvent,
    )>,
    lifecycle_precapture_diagnostic_events: HashSet<(
        crate::compositor::PresentationRetainedVisualPayloadId,
        state::LifecyclePreCaptureEvent,
    )>,
    retained_lifecycle_payloads: state::RetainedLifecyclePayloadStore,
    window_exit_payloads: state::WindowExitPayloadStore,
    lifecycle_animation_renderer_available: Option<bool>,
    lifecycle_squash_renderer_available: Option<bool>,
    presented_lifecycle_physical: state::PresentedLifecyclePhysicalState,
    presented_presentation: Option<PresentationFrameSnapshot>,
    presented_canonical_scene: Option<PresentedCanonicalSceneSnapshot>,
    presented_window_geometries: Vec<PresentedWindowGeometry>,
    /// Windows each secondary head last presented, in global logical space
    /// and sorted by root surface. They stand in for windows the native head
    /// does not show, so pointer input reaches windows on other outputs.
    secondary_presented_window_geometries: HashMap<OutputId, Vec<PresentedWindowGeometry>>,
    presented_presentation_frame_id: u64,
    scene_work_index: SceneWorkIndex,
    pub(in crate::compositor) tiled_layout: TiledLayoutManager,
    pub(in crate::compositor) tiled_resize_session: Option<TiledResizeSession>,
    pub(in crate::compositor) pending_tiled_resize: Option<PendingTiledResize>,
    pub(in crate::compositor) layout_generation: LayoutGeneration,
    layout_batch_depth: u8,
    layout_batch_scene_effect: bool,
    pub(in crate::compositor) layout_animation_epoch: Option<AnimationTime>,
    pub(in crate::compositor) pending_presentation_geometry_transaction:
        Option<state::PendingPresentationGeometryTransaction>,
    /// Roots whose mode-transition geometry animation (maximize or fullscreen
    /// enter/exit) lifts them above Top-layer surfaces until it settles.
    pub(in crate::compositor) mode_transition_raise_roots: HashSet<u32>,
    window_resize_morphs: state::resize_morph::ResizeMorphState,
    /// Windows pushed aside by Slide Back and the leg they are on.
    pub(in crate::compositor) window_slide_back:
        HashMap<u32, state::window_slide_back::SlideBackPhase>,
    tiled_layout_dirty: HashSet<WorkspaceLocation>,
    tiled_floating_restores: HashMap<WindowId, WindowGeometry>,
    next_surface_id: u32,
    buffer_ids: BufferIdAllocator,
    surface_resources: HashMap<u32, wl_surface::WlSurface>,
    fifo_resources: HashMap<u32, wp_fifo_v1::WpFifoV1>,
    commit_timer_resources: HashMap<u32, wp_commit_timer_v1::WpCommitTimerV1>,
    tearing_control_resources: HashMap<u32, wp_tearing_control_v1::WpTearingControlV1>,
    content_type_resources: HashMap<u32, wp_content_type_v1::WpContentTypeV1>,
    active_fifo_barriers: HashMap<u32, ActiveFifoBarrier>,
    active_commit_timing_targets:
        HashMap<u32, Vec<(u64, SurfaceCommitSequence, CommitTimingReadiness)>>,
    /// Opt-in workaround for suspected client-side partial-present corruption.
    partial_present_hold_enabled: bool,
    /// Content updates held as partial frames in a fresh dmabuf, with their
    /// forward-progress deadline (state/partial_present_hold.rs).
    partial_present_holds: HashMap<SurfaceCommitId, u64>,
    recent_dmabuf_buffers: HashMap<u32, VecDeque<BufferId>>,
    next_fifo_barrier_generation: u64,
    surface_pacing_readiness_generation: u64,
    surface_pacing_serviced_generation: u64,
    surface_pacing_deadline_cache: Cell<Option<u64>>,
    surface_pacing_deadline_cache_valid: Cell<bool>,
    surface_pacing_deadline_recomputations: Cell<u64>,
    commit_timing_planning_pending: bool,
    commit_timing_planning_generation: u64,
    commit_timing_planning_signature: u64,
    surface_pacing_metrics: SurfacePacingMetrics,
    output_resources: Vec<OutputBinding>,
    xdg_output_resources: Vec<zxdg_output_v1::ZxdgOutputV1>,
    workspace_protocol: WorkspaceProtocolState,
    fractional_scale_resources: HashMap<u32, Vec<wp_fractional_scale_v1::WpFractionalScaleV1>>,
    keyboard_resources: Vec<wl_keyboard::WlKeyboard>,
    pointer_resources: Vec<wl_pointer::WlPointer>,
    relative_pointer_resources: Vec<RelativePointerResource>,
    relative_pointer_resources_generation: u64,
    locked_relative_recipient_cache: LockedRelativeRecipientCache,
    idle_inhibitor_resources: Vec<IdleInhibitorBinding>,
    idle_manager: IdleManager,
    output_size: OutputSize,
    output_physical_size_mm: (i32, i32),
    output_scale: OutputScale,
    output_refresh: OutputRefreshRate,
    presentation_clock: PresentationClock,
    focused_surface: Option<wl_surface::WlSurface>,
    focused_window_id: Option<WindowId>,
    focus_generation: u64,
    keyboard_surface: Option<wl_surface::WlSurface>,
    keyboard_surface_to_restore: Option<wl_surface::WlSurface>,
    shortcut_inhibition: ShortcutInhibitionRegistry,
    keyboard_state: KeyboardStateHandle,
    pressed_keys: HashSet<u32>,
    keyboard_configuration_source: crate::control_snapshots::KeyboardConfigurationSource,
    keyboard_configuration_persistence: crate::control_snapshots::KeyboardConfigurationPersistence,
    keyboard_environment_override_active: bool,
    pointer_surface: Option<wl_surface::WlSurface>,
    pointer_constraint_runtime: PointerConstraintRuntimeState,
    relative_motion_debug: RelativeMotionDebugState,
    pending_pointer_constraint_backend_requests: Vec<PointerConstraintBackendRequest>,
    cursor_visibility: CursorVisibilityState,
    pointer_entered_surfaces: Vec<(wl_pointer::WlPointer, wl_surface::WlSurface)>,
    pointer_enter_serials: Vec<PointerEnterSerial>,
    surface_role_lifecycles: HashMap<u32, SurfaceRoleLifecycle>,
    surface_client_ids: HashMap<u32, ClientId>,
    terminal_client_ids: HashSet<ClientId>,
    pending_client_resource_exhaustions: Vec<PendingClientResourceExhaustion>,
    pending_client_resource_exhaustion_clients: HashSet<ClientId>,
    pub(in crate::compositor) desktop_windows: HashMap<WindowId, DesktopWindow>,
    pub(in crate::compositor) window_by_root_surface: HashMap<u32, WindowId>,
    pub(in crate::compositor) window_by_x11_handle: HashMap<X11WindowHandle, WindowId>,
    pub(in crate::compositor) next_window_id: u64,
    pub(in crate::compositor) pending_x11_activation: Option<PendingX11Activation>,
    pub(in crate::compositor) pending_xwayland_restores: HashMap<WindowId, PendingXwaylandRestore>,
    pub(in crate::compositor) workspace_manager: WorkspaceManager,
    pub(in crate::compositor) workspace_presentation:
        state::workspace_presentation::WorkspacePresentationState,
    pub(in crate::compositor) special_workspace_presentation:
        state::special_workspace_presentation::SpecialWorkspacePresentationState,
    pub(in crate::compositor) window_stacking: Vec<WindowId>,
    /// Windows slid to the edges by a click on the bare desktop.
    workspace_overview: Option<state::workspace_overview::WorkspaceOverview>,
    workspace_overview_keys: HashSet<u32>,
    workspace_overview_buttons: HashSet<u32>,
    workspace_overview_observers:
        Vec<crate::astrea_overview::server::astrea_overview_v1::AstreaOverviewV1>,
    /// Desktops created from the Spaces bar; listed while empty until the user
    /// enters and leaves them still empty.
    kept_workspaces: std::collections::BTreeSet<crate::wm::WorkspaceId>,
    /// Names the user gave desktops; the rest show their default name.
    workspace_names: HashMap<crate::wm::WorkspaceId, String>,
    pub(in crate::compositor) desktop_reveal: Option<state::desktop_reveal::DesktopReveal>,
    /// A left press on the bare desktop that may still turn out a click.
    desktop_press: Option<state::desktop_reveal::DesktopPress>,
    pub(in crate::compositor) applied_override_redirect_stack: Option<(XwaylandGeneration, u64)>,
    xwayland_scene_batch: XwaylandSceneBatchState,
    pub(in crate::compositor) backend_commands: Vec<window_backend::WindowBackendCommand>,
    cursor_surface_ids: HashSet<u32>,
    /// Shake-to-find magnification owns the cursor image: client cursor
    /// surfaces yield to the (magnified) theme cursor while it is set.
    cursor_magnifier_active: bool,
    focused_client_cursor: Option<ClientCursorChoice>,
    client_cursor_surfaces: HashMap<u32, RenderableSurface>,
    /// SHM cursors with no visible alpha, classified once per buffer publication.
    transparent_cursor_surfaces: HashSet<u32>,
    xwayland: XwaylandCompositorState,
    surface_damage_journals: HashMap<u32, SurfaceDamageJournal>,
    // Monotonic damage-accounting baseline. NoVisualChange may advance it
    // without asserting that a physical output presentation occurred.
    presented_surface_commits: HashMap<u32, SurfaceCommitCounter>,
    presented_surface_commit_generations: HashMap<u32, u64>,
    surface_presentation_generations: HashMap<u32, u64>,
    next_surface_presentation_generation: u64,
    surface_publications: HashMap<u32, SurfacePublicationState>,
    active_surface_presentation_commits: HashMap<u32, ActiveSurfacePresentationCommit>,
    surface_topology: SurfaceTopologyState,
    surface_transactions: SurfaceTransactionState,
    current_surface_buffers: HashMap<u32, CurrentSurfaceBuffer>,
    committed_explicit_xdg_window_geometries: HashMap<u32, CommittedExplicitXdgWindowGeometry>,
    pending_xdg_window_geometry_requests: HashMap<u32, XdgWindowGeometry>,
    surface_tree_xdg_geometry_publications: HashMap<u32, PendingXdgGeometryPublication>,
    surface_tree_pending_resize_completions: Vec<(u32, ResizeCommitSnapshot)>,
    surface_tree_pending_window_open_animations: Vec<u32>,
    surface_output_memberships: HashMap<u32, SurfaceOutputMembership>,
    preferred_output_transform: Option<wl_output::Transform>,
    xdg_surface_resources: HashMap<u32, xdg_surface::XdgSurface>,
    xdg_surface_wm_bases: HashMap<u32, xdg_wm_base::XdgWmBase>,
    xdg_surface_lifecycles: HashMap<u32, XdgSurfaceLifecycle>,
    xdg_decoration_states: HashMap<u32, WindowDecorationState>,
    xdg_decoration_resources: HashMap<u32, zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1>,
    decoration_button_capture: Option<DecorationButtonCapture>,
    decoration_button_hover: Option<(WindowId, DecorationButtonKind)>,
    decoration_titlebar_click_capture: Option<(WindowId, u32)>,
    pending_titlebar_move: Option<state::BeginWindowInteraction>,
    decoration_last_titlebar_click: Option<(WindowId, Instant, f64, f64)>,
    decoration_theme: DecorationThemeSnapshot,
    decoration_theme_error: Option<String>,
    toplevel_surfaces: HashMap<u32, ToplevelSurface>,
    layer_surfaces: HashMap<u32, LayerSurfaceRole>,
    paper_wallpaper_cache: std::cell::Cell<Option<(Option<crate::core::OutputId>, Option<u32>)>>,
    // Monotonic allocator for provisional registration order and map/remap lifecycle order.
    layer_surface_order: u64,
    exclusive_keyboard_layer_surface: Option<u32>,
    last_application_keyboard_focus: Option<wl_surface::WlSurface>,
    window_interaction: Option<WindowInteraction>,
    interaction_cursor_override: Option<InteractionCursorOverride>,
    // Resize cursor shown while the pointer hovers a client-decorated border band.
    border_resize_hover_cursor: Option<InteractionCursorShape>,
    // Cursor shape last shown for the live Wayland drag (its negotiated action).
    dnd_cursor_shape: Option<u32>,
    fullscreen_presentation_roots: Vec<u32>,
    vrr_owner_epochs: VrrOwnerEpochs,
    fullscreen_workspaces: HashMap<WindowId, state::FullscreenWorkspace>,
    resize_configure_flows: HashMap<u32, ResizeConfigureFlow>,
    toplevel_visual_geometries: HashMap<u32, ToplevelVisualGeometry>,
    pending_normal_restores: HashMap<u32, PendingNormalRestore>,
    active_toplevel_resizes: HashMap<u32, ActiveToplevelResize>,
    pending_xwayland_visual_content: HashSet<u32>,
    next_window_interaction_id: u64,
    next_resize_interaction_id: u64,
    window_interaction_release_metrics: WindowInteractionReleaseMetrics,
    window_interaction_terminal_refresh_pending: bool,
    window_interaction_terminal_refresh_root_surface_id: Option<u32>,
    workspace_scene_transition_active: bool,
    /// Launch-on-empty spawns issued for a special workspace whose first
    /// window has not mapped yet, keyed by special id, with the issue time.
    special_workspace_launch_pending: HashMap<crate::wm::SpecialWorkspaceId, std::time::Instant>,
    window_interaction_release_debug: VecDeque<WindowInteractionReleaseDebugRecord>,
    next_resize_configure_sequence: u64,
    next_surface_commit_sequence: u64,
    commit_debug: CommitDebugState,
    resize_flow_metrics: ResizeFlowMetrics,
    xdg_configure_serials: HashMap<u32, XdgConfigureSerialState>,
    xdg_activation_sync_pending: bool,
    last_pointer_x: f64,
    last_pointer_y: f64,
    last_pointer_motion_usec: Option<u64>,
    pending_window_interaction_pointer: Option<(WindowInteractionId, f64, f64)>,
    pending_floating_resize: Option<PendingFloatingResize>,
    resize_configure_lead: ResizeConfigureLead,
    /// Per-instance override of `resize_visual_client_led` (tests).
    resize_visual_override: Option<bool>,
    last_relative_pointer_motion: Option<RelativePointerMotion>,
    last_pointer_press: Option<PointerPress>,
    /// A press that focused a window without raising it yet; see
    /// `activate_desktop_window_deferring_raise`.
    deferred_press_raise: Option<state::DeferredPressRaise>,
    held_pointer_buttons: Vec<PointerPress>,
    implicit_pointer_grab: Option<ImplicitPointerGrab>,
    recent_input_serials: Vec<InputSerial>,
    active_dmabuf_buffers: ActiveDmabufBuffers,
    kms_buffer_owners: crate::native::kms_buffer_ownership::KmsBufferOwners,
    // Outstanding physical uses of a known explicit token. Inline storage
    // for the usual single-buffer case. true means a terminal proof arrived.
    explicit_release_uses: HashMap<(u64, u64), smallvec::SmallVec<[(BufferId, bool); 1]>>,
    pending_dmabuf_buffer_releases: Vec<DmabufReleaseObligation>,
    deferred_dmabuf_buffer_releases: Vec<DmabufReleaseObligation>,
    explicit_release_signal_retries: Vec<DmabufReleaseObligation>,
    /// wl_surface.get_release callbacks of applied or discarded content
    /// updates, waiting for the release of their buffer token.
    buffer_release_callbacks: HashMap<BufferReleaseCallbackKey, Vec<wl_callback::WlCallback>>,
    session_lock: session_lock::SessionLockState,
    login_reveal: login_reveal::LoginReveal,
    idle_notify: idle_notify::IdleNotifyState,
    image_copy_capture: image_copy_capture::ImageCopyCaptureState,
    ext_toplevel_lists: Vec<ext_foreign_toplevel::ExtToplevelListBinding>,
    ext_toplevel_identifiers: ext_foreign_toplevel::ExtToplevelIdentifiers,
    pointer_gestures: pointer_gestures::PointerGestureState,
    text_input: text_input::TextInputRuntime,
    single_pixel_buffer_files: single_pixel_buffer::SinglePixelBufferFiles,
    xdg_foreign: xdg_foreign::XdgForeignState,
    toplevel_drag: xdg_toplevel_drag::ToplevelDragState,
    security_contexts: security_context::SecurityContexts,
    dmabuf_gpu_release_leases: HashMap<DmabufGpuReleaseLeaseId, DmabufGpuReleaseLease>,
    buffer_release_metrics: BufferReleaseMetrics,
    shm_buffer_lifetime_metrics: ShmBufferLifetimeMetrics,
    frame_callback_metrics: FrameCallbackMetrics,
    pending_acquire_watch_changes: Vec<AcquireWatchChange>,
    external_acquire_readiness: bool,
    /// The window an agent is driving: it counts as visible for frame work, so
    /// it is not suspended and keeps painting while covered or minimized.
    agent_awake_window: Option<WindowId>,
    agent: agent_input::AgentSeat,
    agent_pointer: agent_pointer::AgentPointer,
    roused: rouse::Roused,
    pending_frame_callbacks: Vec<wl_callback::WlCallback>,
    visible_pending_frame_callbacks: Vec<wl_callback::WlCallback>,
    pending_frame_callback_surfaces: HashMap<ObjectId, u32>,
    pending_frame_callback_timing: HashMap<ObjectId, FrameCallbackTimingEvidence>,
    surface_frame_clock: HashMap<u32, SurfaceFrameClockState>,
    visible_pending_frame_callback_count: usize,
    // A conservative full-scene proof, never a per-repaint consumer list.
    frame_occlusion_key: Option<FrameOcclusionKey>,
    frame_occluded_roots: HashSet<u32>,
    pending_presentation_feedbacks: Vec<PendingPresentationFeedback>,
    frame_eligible_pending_presentation_feedbacks: Vec<PendingPresentationFeedback>,
    frame_eligible_pending_presentation_feedback_count: usize,
    frame_batches: HashMap<CompositorFrameBatchId, CompositorFrameBatch>,
    retired_frame_batches: HashMap<CompositorFrameBatchId, CompositorFrameBatch>,
    presentation_feedback_batches: HashMap<PresentationFeedbackBatchId, PresentationFeedbackBatch>,
    next_frame_batch_id: u64,
    next_presentation_feedback_batch_id: u64,
    next_legacy_output_frame_id: u64,
    legacy_prepared_frame_batch: Option<CompositorFrameBatchId>,
    legacy_submitted_frame_batch: Option<CompositorFrameBatchId>,
    // Output whose head is presenting (`None` = native) and the other
    // outputs' prepared/submitted batch slots; see state/output_presentation.rs.
    presenting_output: Option<OutputId>,
    parked_output_frame_slots: HashMap<
        Option<OutputId>,
        (
            Option<CompositorFrameBatchId>,
            Option<CompositorFrameBatchId>,
        ),
    >,
    pending_surface_presentation_feedbacks: HashMap<u32, Vec<RequestedPresentationFeedback>>,
    frame_clock_start: Option<Instant>,
    next_configure_serial: u32,
    render_generation: u64,
    cursor_generation: u64,
    surface_tree_generation: Option<u64>,
    surface_tree_pointer_focus_refresh_pending: bool,
    surface_tree_confined_region_refresh_pending: bool,
    scene_render_generation: u64,
    frame_visibility_epoch: u64,
    // Only raw geometric fullscreen coverage; effects and physical state stay live.
    fullscreen_tree_coverage_cache: Cell<Option<((u64, u32, u32, u32), bool)>>,
    effect_scene_summary: EffectSceneSummary,
    internal_surface_effects: HashMap<u32, ResolvedEffectInstance>,
    protocol_surface_effects: HashMap<SurfaceEffectBindingKey, ProtocolSurfaceEffectBinding>,
    surface_effect_binding_owners: SurfaceEffectBindingOwners,
    trusted_effect_registry: crate::effects::TrustedEffectRegistry,
    background_effect_enabled: bool,
    blur_assignment: crate::compositor::blur_assignment::BlurAssignmentResolver,
    app_vrr_rules: crate::display_vrr::AppVrrRules,
    // Logical-pixel radius of ordinary window corners; zero disables rounding.
    window_corner_radius: f32,
    background_effect_resources: HashMap<u32, ObjectId>,
    background_effect_coverage_resources: HashMap<u32, ObjectId>,
    background_effect_surface_ids: HashSet<u32>,
    #[allow(dead_code)] // Consumed by the internal effect assignment API as presets are enabled.
    next_internal_effect_instance_id: u64,
    next_protocol_effect_instance_id: u64,
    next_protocol_surface_binding_id: u64,
    pointer_hit_generation: u64,
    interaction_topology_generation: u64,
    render_generation_cause: RenderGenerationCause,
    surface_origin_cache_generation: Option<u64>,
    surface_origin_cache: Vec<(i32, i32)>,
    visual_stack_groups_cache_topology_generation: Option<u64>,
    visual_stack_groups_cache: Vec<VisualStackGroup>,
    pointer_scene_hit_cache: Option<PointerSceneHitCache>,
    pointer_hit_instrumentation_enabled: bool,
    pointer_hit_metrics: PointerInputMetrics,
    gpu_protocol_capabilities: GpuProtocolCapabilities,
    dmabuf_feedback: EglGlesDmabufFeedback,
    dmabuf_main_device: u64,
    dmabuf_main_device_path: Option<String>,
    /// Executable names that still get `main_device` at linux-dmabuf v6.
    legacy_dmabuf_main_device_executables: Vec<String>,
    dmabuf_scanout_capabilities: Option<DirectScanoutFeedbackCapabilities>,
    dmabuf_scanout_target_device_override: Option<u64>,
    dmabuf_kms_preferred_state: DmabufKmsPreferredState,
    dmabuf_feedback_resources: HashMap<ObjectId, LiveDmabufFeedbackResource>,
    dmabuf_surface_scanout_hints: HashSet<u32>,
    /// Hinted surfaces whose window was already fullscreen when they asked for
    /// feedback. They keep the offer for as long as it stays fullscreen.
    dmabuf_fullscreen_scanout_offers: HashSet<u32>,
    /// First buffer registration after an emitted scanout offer in the
    /// current allocation contract. Ordering evidence, not allocation flags.
    dmabuf_scanout_buffer_floors: HashMap<u32, u64>,
    dmabuf_scanout_candidate_surface: Option<u32>,
    dmabuf_feedback_updates: u64,
    dmabuf_feedback_duplicate_suppressed: u64,
    syncobj_device: Option<DrmSyncobjDevice>,
    clipboard_bridge: Option<Box<dyn ClipboardBridge>>,
    selection_state: SelectionState,
    xwayland_selection_data_requests: VecDeque<crate::xwayland::XwaylandSelectionDataRequest>,
    xwayland_dnd_data_requests: VecDeque<crate::xwayland::XwaylandDndDataRequest>,
    xwayland_dnd_outbox: crate::xwayland::XwaylandDndOutbox,
    xwayland_dnd_outbox_overflow_in_progress: bool,
    xwayland_dnd_cancel_in_progress: bool,
    xwayland_dnd_cancel_outbox_overflowed: bool,
    last_xwayland_dnd_offer_id: Option<crate::xwayland::XwaylandDndOfferId>,
    next_dnd_session_serial: u64,
    next_selection_source_key: u64,
    data_sources: HashMap<ObjectId, ClipboardDataSource>,
    data_devices: Vec<ClipboardDataDevice>,
    data_offers: HashMap<ObjectId, ClipboardDataOffer>,
    primary_sources: HashMap<ObjectId, PrimarySourceBinding>,
    primary_devices: Vec<PrimaryDeviceBinding>,
    primary_offers: HashMap<ObjectId, PrimaryOfferBinding>,
    data_control_sources: HashMap<ObjectId, DataControlSourceBinding>,
    data_control_devices: Vec<DataControlDeviceBinding>,
    data_control_offers: HashMap<ObjectId, DataControlOfferBinding>,
    active_drag: Option<ActiveDrag>,
    popup_surfaces: HashMap<u32, PopupSurface>,
    popup_grab_stack: Vec<u32>,
    popup_nodes: HashMap<u32, PopupNode>,
    popup_grab: Option<PopupGrab>,
    next_popup_grab_generation: u64,
    activation_tokens: HashMap<String, ActivationTokenState>,
    pending_activation_tokens: HashMap<u32, PendingActivationToken>,
    next_activation_token_serial: u64,
    pending_color_info: Vec<color::PendingColorInfo>,
    astrea_shortcut_registry: AstreaShortcutRegistry,
    astrea_toplevel_publisher: AstreaToplevelPublisher,
    toplevel_icons: toplevel_icon::ToplevelIcons,
    xdg_dialogs: HashMap<u32, (ObjectId, bool)>,
    pub(in crate::compositor) workspace_presence_dirty: bool,
    astrea_toplevel_authorized_clients: HashSet<ClientId>,
    astrea_shell_authenticated_clients: HashSet<ClientId>,
    astrea_screen_captures: HashMap<ClientId, AstreaScreenCapturePending>,
    screencopy_pending: VecDeque<ScreencopyPending>,
    window_capture_dmabuf_formats: Vec<gpu_protocol_capabilities::GpuFormat>,
    /// Last copy taken per screencopy stream, for `copy_with_damage`.
    screencopy_baselines: HashMap<screencopy::ScreencopyStreamKey, screencopy::ScreencopyBaseline>,
    wlr_toplevel_managers: Vec<wlr_foreign_toplevel::WlrToplevelManagerBinding>,
    wlr_minimize_hints: HashMap<WindowId, wlr_foreign_toplevel::WlrMinimizeHint>,
    astrea_shell_client_pids: HashSet<u32>,
    // Start-time identity for the selection exception; PID alone is reusable.
    astrea_shell_registered_process_start_times: HashMap<u32, u64>,
    astrea_shell_capability_verifier:
        Option<astrea_shell_capability::AstreaShellCapabilityVerifier>,
    typhon_socket_name: Option<String>,
    pending_process_launches: VecDeque<PendingProcessLaunch>,
    /// The renderer shows its own static wallpaper over the shell's surface.
    native_wallpaper_active: bool,
    native_wallpaper_watches: Vec<astrea_native_wallpaper_v1::AstreaNativeWallpaperV1>,
    compliance_metrics: CoreComplianceMetrics,
    protocol_error_trace: ProtocolErrorTrace,
    lifecycle_compatibility_trace: LifecycleCompatibilityTrace,
    surface_pipeline_trace: SurfacePipelineTrace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct PendingX11Activation {
    pub(in crate::compositor) window_id: WindowId,
    pub(in crate::compositor) handle: X11WindowHandle,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::compositor) struct PendingXwaylandRestore {
    pub(in crate::compositor) window_id: WindowId,
    pub(in crate::compositor) handle: X11WindowHandle,
    pub(in crate::compositor) minimized_target:
        Option<crate::window_lifecycle_animation::ResolvedLifecycleTarget>,
    pub(in crate::compositor) last_source_wait_fingerprint: Option<u64>,
    pub(in crate::compositor) suppressed_source_wait_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum PendingXwaylandRestoreCancellationReason {
    AssociationIdentityMismatch,
    WindowDestroyed,
    XwaylandGenerationEnded,
}

impl PendingXwaylandRestoreCancellationReason {
    pub(in crate::compositor) const fn as_str(self) -> &'static str {
        match self {
            Self::AssociationIdentityMismatch => "association_identity_mismatch",
            Self::WindowDestroyed => "window_destroyed",
            Self::XwaylandGenerationEnded => "xwayland_generation_ended",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::compositor) enum LifecycleRenderTerminalEvent {
    Presented,
    Retired,
}
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameBatchDiscardReason {
    RenderFailure,
    FatalOutputFailure,
    SuspendAbandonment,
    OutputDestroyed,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct SurfacePresentationKey {
    surface_id: u32,
    generation: u64,
}

/// Immutable identity of one client Content Update that can be sampled by a
/// physically submitted frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SurfacePresentationCommitKey {
    pub surface_id: u32,
    pub presentation_generation: u64,
    pub commit_sequence: SurfaceCommitSequence,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfacePresentationChange {
    Unchanged,
    Advanced,
    Unknown,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceDamageSample {
    key: SurfacePresentationKey,
    commit: SurfaceCommitCounter,
    change: SurfacePresentationChange,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceDamageSettlement {
    Presented,
    NoVisualChange,
}
#[doc(hidden)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SurfaceDamagePresentation {
    sampled_commits: Vec<SurfaceDamageSample>,
}

impl SurfaceDamagePresentation {
    pub const fn is_empty(&self) -> bool {
        self.sampled_commits.is_empty()
    }

    pub fn contains_surface_id(&self, surface_id: u32) -> bool {
        self.sampled_commits
            .iter()
            .any(|sample| sample.key.surface_id == surface_id)
    }

    pub fn is_exclusive_surface_id(&self, surface_id: u32) -> bool {
        self.is_exclusive_surface_id_excluding(surface_id, None)
    }

    pub fn is_exclusive_surface_id_excluding(
        &self,
        surface_id: u32,
        ignored_surface_id: Option<u32>,
    ) -> bool {
        !self.sampled_commits.is_empty()
            && self.sampled_commits.iter().any(|sample| {
                sample.key.surface_id == surface_id
                    && sample.change == SurfacePresentationChange::Advanced
            })
            && self.sampled_commits.iter().all(|sample| {
                sample.key.surface_id == ignored_surface_id.unwrap_or(u32::MAX)
                    || (sample.key.surface_id == surface_id
                        && sample.change == SurfacePresentationChange::Advanced)
                    || sample.change == SurfacePresentationChange::Unchanged
            })
    }
}

#[cfg(test)]
impl SurfaceDamagePresentation {
    pub(crate) fn sampled_surface_ids_for_test(&self) -> Vec<u32> {
        self.sampled_commits
            .iter()
            .map(|sample| sample.key.surface_id)
            .collect()
    }

    pub(crate) fn surface_change_for_id(
        &self,
        surface_id: u32,
    ) -> Option<SurfacePresentationChange> {
        self.sampled_commits
            .iter()
            .find(|sample| sample.key.surface_id == surface_id)
            .map(|sample| sample.change)
    }
}
#[derive(Debug, Clone)]
pub struct PendingProcessLaunch {
    pub argv: Vec<String>,
    pub request: astrea_launch_request_v1::AstreaLaunchRequestV1,
}
#[derive(Debug, Clone)]
struct AstreaShortcutRegistration {
    resource: astrea_shortcut_v1::AstreaShortcutV1,
    namespace: String,
    name: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImplicitPointerRouting {
    Normal,
    WaylandDnd,
}
#[derive(Debug, Clone)]
struct ImplicitPointerGrab {
    surface: wl_surface::WlSurface,
    root_surface_id: u32,
    // Client routing belongs to the physical grab through DnD cancellation.
    routing: ImplicitPointerRouting,
}
#[derive(Debug, Default)]
struct RelativeMotionDebugState {
    pending_drop_reason: Option<String>,
    pending_drop_count: u32,
    last_drop_log: Option<Instant>,
    last_route_snapshot_log: Option<Instant>,
    dispatch_total: u64,
}
#[derive(Debug, Clone)]
struct RelativePointerResource {
    resource: zwp_relative_pointer_v1::ZwpRelativePointerV1,
    source_pointer: wl_pointer::WlPointer,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LockedRelativeRecipientCacheKey {
    resource_generation: u64,
    constraint_generation: u64,
    surface_id: u32,
    source_pointer_id: u32,
}
#[derive(Debug, Default)]
struct LockedRelativeRecipientCache {
    key: Option<LockedRelativeRecipientCacheKey>,
    recipients: Vec<RelativePointerResource>,
    frame_pointers: Vec<wl_pointer::WlPointer>,
    exact_source_pointer_count: usize,
    same_client_count: usize,
    same_seat_count: usize,
    stale_count: usize,
    cross_client_count: usize,
}
impl LockedRelativeRecipientCache {
    fn matches(&self, key: LockedRelativeRecipientCacheKey) -> bool {
        self.key == Some(key)
    }

    fn invalidate(&mut self) {
        self.key = None;
    }
}
#[derive(Debug, Clone)]
struct DataOfferData {
    target_client_id: ClientId,
    source_generation: u64,
    kind: DataOfferKind,
}

#[derive(Debug, Clone)]
struct ClipboardDataSource {
    source: wl_data_source::WlDataSource,
    selection_key: SelectionSourceKey,
    client_id: ClientId,
    mime_types: Vec<String>,
    use_state: DataSourceUse,
    actions: u32,
    actions_set: bool,
}
mod clipboard_state;
use clipboard_state::*;
use clipboard_state::{DataDeviceData, DataSourceData};
mod state;
#[doc(hidden)]
pub use presented_frame::{
    PresentedCanonicalSceneSnapshot, PresentedSurfaceContentEvidence, WindowExitFrameEvidence,
};
pub use presented_frame::{PresentedFramePublication, PresentedLifecycleScene};
pub use state::resize_morph::ResizeMorphSample;
#[doc(hidden)]
pub use state::scene_order::lifecycle_marker_scene_band;
pub use state::special_workspace_presentation::{
    SPECIAL_WORKSPACE_SLIDE_OFFSET_FRACTION, SpecialWorkspaceMotionKind,
    SpecialWorkspacePresentationSample, SpecialWorkspaceTrackSample,
};
#[doc(hidden)]
pub use state::window_exit_retained::{
    WindowExitFrozenContent, WindowExitPainterOrder, WindowExitRenderGroup, WindowExitSurfaceMerge,
    window_exit_stack_order_key,
};
pub use state::workspace_presentation::{
    WallpaperEcho, WorkspaceFramePresentationScene, WorkspaceLogicalClip,
    WorkspacePresentationParticipant, WorkspacePresentationSample,
    WorkspacePresentationTransitionId,
};
use state::*;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod workspace_protocol_tests;
