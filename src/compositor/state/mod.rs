use super::*;

#[derive(Debug, Clone, Copy)]
pub(in crate::compositor) struct WindowOpenPresentationOwnership {
    scene_node_id: crate::core::SceneNodeId,
    geometry: Option<crate::presentation_animation::PresentationTransactionMember>,
    opacity: Option<crate::presentation_animation::PresentationTransactionMember>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::compositor) struct WindowOpenPresentationActivity {
    pub geometry_exact: bool,
    pub opacity_exact: bool,
}

impl WindowOpenPresentationActivity {
    pub const fn is_active(self) -> bool {
        self.geometry_exact || self.opacity_exact
    }
}

mod acquire_readiness;
mod active_scene;
mod client_lifecycle;
mod commit_timing_runtime;
mod cursor;
mod data_device;
mod desktop_windows;
mod direct_scanout;
#[cfg(test)]
mod direct_scanout_tests;
mod dmabuf_feedback;
mod frame_callbacks;
mod frames;
mod fullscreen;
mod helpers;
mod hit_testing;
mod input_dispatch;
pub(in crate::compositor) use input_dispatch::send_pointer_axis_frame_to_resource;
mod input_resources;
mod lifecycle_animation;
mod lifecycle_effects;
mod lifecycle_physical;
mod lifecycle_precapture;
pub(crate) mod lifecycle_retained;
mod lifecycle_surface_snapshot;
#[cfg(test)]
mod lifecycle_surface_snapshot_tests;
pub(in crate::compositor) mod outside_press;
mod output_membership;
mod output_presentation;
mod output_state;
mod override_redirect_stack;
mod pointer_constraint_region;
mod pointer_constraints;
mod overlay_promotion;
#[cfg(test)]
mod overlay_promotion_tests;
mod presentation_coverage;
mod resize;
pub(in crate::compositor) mod resize_morph;
mod roles;
mod scene;
pub(crate) mod scene_order;
#[cfg(test)]
mod scene_tests;
mod scene_work;
mod selection_runtime;
mod shortcut_inhibition;
mod shortcuts;
mod shutdown;
mod subsurfaces;
mod support_types;
mod surface_commit_cursor;
mod surface_commit_placement;
mod surface_commits;
mod surface_focus;
mod surface_mapping;
mod surface_pacing;
mod surface_publication;
mod surface_topology;
#[cfg(test)]
#[path = "surface_transactions/tests/ownership.rs"]
mod surface_transaction_ownership_tests;
pub(super) mod surface_transactions;
pub(in crate::compositor) use lifecycle_effects::translate_and_clip_effect_instance;
pub(in crate::compositor) use surface_topology::SurfaceTopologyState;
mod csd_border_resize;
pub(in crate::compositor) mod desktop_reveal;
mod partial_present_hold;
pub(in crate::compositor) mod special_workspace_presentation;
mod surface_tree_readiness;
mod surfaces;
mod synchronized_cache;
mod tiled_layout;
mod tiled_resize;
mod window_actions;
mod window_close_animation;
mod window_corners;
mod window_decoration;
mod window_exit_physical;
pub(crate) mod window_exit_retained;
mod window_interaction;
mod window_open_animation;
mod window_resize;
pub(in crate::compositor) mod window_slide_back;
mod windows;
pub(in crate::compositor) mod workspace_overview;
pub(in crate::compositor) mod workspace_presentation;
mod workspaces;
mod xdg_geometry;
mod xdg_lifecycle;
mod xwayland_dnd;
mod xwayland_mode;
mod xwayland_scene;
mod xwayland_windows;

pub(crate) use lifecycle_physical::PresentedLifecyclePhysicalState;
pub use lifecycle_retained::PresentationRetainedVisualPayloadId;
pub(crate) use lifecycle_retained::{LifecyclePreCaptureEvent, RetainedLifecyclePayloadStore};
pub(crate) use lifecycle_surface_snapshot::RetainedSurfacePresentationSnapshot;
pub(crate) use override_redirect_stack::OverrideRedirectStackSnapshotResult;
pub(crate) use window_exit_retained::WindowExitPayloadStore;

#[allow(unused_imports)]
pub(in crate::compositor) use xwayland_scene::{
    XwaylandSceneBatchDirty, XwaylandSceneBatchMetrics, XwaylandSceneBatchState,
};
pub use xwayland_scene::{
    XwaylandSceneBatchError, XwaylandSceneBatchToken, XwaylandSceneMetricsSnapshot,
};

#[allow(unused_imports)]
pub(in crate::compositor) use active_scene::*;
#[allow(unused_imports)]
pub(in crate::compositor) use client_lifecycle::*;
pub(in crate::compositor) use commit_timing_runtime::CommitTimingTargetClaim;
pub use commit_timing_runtime::{
    CommitTimingClockMappingMetadata, CommitTimingClockSample, CommitTimingPlanningCandidate,
    CommitTimingReadiness, CommitTimingSchedulerDeadline,
};
#[allow(unused_imports)]
pub(super) use commit_timing_runtime::{
    CommitTimingRevalidation, revalidate_commit_timing_readiness, timestamp_as_nanos_u128,
};
#[allow(unused_imports)]
pub(in crate::compositor) use cursor::*;
#[allow(unused_imports)]
pub(in crate::compositor) use data_device::*;
#[allow(unused_imports)]
pub(in crate::compositor) use desktop_windows::*;
pub use direct_scanout::DirectScanoutSceneAnalysis;
#[allow(unused_imports)]
pub(in crate::compositor) use dmabuf_feedback::*;
#[allow(unused_imports)]
pub(crate) use frame_callbacks::*;
#[allow(unused_imports)]
pub(in crate::compositor) use frames::*;
#[allow(unused_imports)]
pub(in crate::compositor) use fullscreen::*;
#[allow(unused_imports)]
pub(in crate::compositor) use helpers::*;
#[allow(unused_imports)]
pub(in crate::compositor) use hit_testing::*;
#[allow(unused_imports)]
pub(in crate::compositor) use input_dispatch::*;
#[allow(unused_imports)]
pub(in crate::compositor) use input_resources::*;
#[allow(unused_imports)]
pub(in crate::compositor) use output_membership::*;
#[allow(unused_imports)]
pub(in crate::compositor) use output_state::*;
pub(in crate::compositor) use pointer_constraint_region::*;
#[allow(unused_imports)]
pub(in crate::compositor) use pointer_constraints::*;
#[allow(unused_imports)]
pub(in crate::compositor) use resize::*;
pub(in crate::compositor) use roles::*;
#[allow(unused_imports)]
pub(in crate::compositor) use scene_order::*;
#[allow(unused_imports)]
pub(in crate::compositor) use scene_work::*;
#[allow(unused_imports)]
pub(in crate::compositor) use selection_runtime::*;
pub(in crate::compositor) use shortcut_inhibition::*;
pub use shortcuts::AstreaShortcutPhase;
#[allow(unused_imports)]
pub(in crate::compositor) use shortcuts::*;
#[allow(unused_imports)]
pub(in crate::compositor) use shutdown::*;
#[allow(unused_imports)]
pub(in crate::compositor) use subsurfaces::*;
#[allow(unused_imports)]
pub(in crate::compositor) use support_types::*;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_commit_cursor::*;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_commit_placement::*;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_commits::*;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_focus::*;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_pacing::{
    ActiveFifoBarrier, CapturedSurfacePacing, FifoBarrierClaim, FifoBarrierClearReason,
    FifoBarrierGeneration, PendingSurfacePacingState,
};
pub use surface_pacing::{CommitTimingConstraint, SurfacePacingMetrics};
pub use surface_transactions::SurfaceTreeTransactionId;
#[allow(unused_imports)]
pub(in crate::compositor) use surface_transactions::{
    ActiveSurfacePresentationCommit, BufferlessSurfaceCommitState,
    MAX_SURFACE_TREE_TRANSACTIONS_PER_ROOT, PendingSurfaceTreeTransaction,
    ReleasedSurfaceTreeState, SurfacePublicationContext, SurfacePublicationDecision,
    SurfacePublicationSource, SurfacePublicationState, SurfaceTreeAcquireDependency,
    SurfaceTreeMergeStats, SurfaceTreeNodeLifetime, SurfaceTreeNodeLifetimes,
    SurfaceTreeSubmissionKind, TransactionOrdering,
};
#[allow(unused_imports)]
pub(in crate::compositor) use surfaces::*;
#[allow(unused_imports)]
pub(in crate::compositor) use tiled_resize::*;
#[allow(unused_imports)]
pub(in crate::compositor) use window_actions::*;
#[allow(unused_imports)]
pub(in crate::compositor) use window_decoration::*;
#[allow(unused_imports)]
pub(in crate::compositor) use window_interaction::*;
#[allow(unused_imports)]
pub(in crate::compositor) use window_resize::*;
#[allow(unused_imports)]
pub(in crate::compositor) use windows::*;
#[allow(unused_imports)]
pub(in crate::compositor) use workspaces::*;
#[allow(unused_imports)]
pub(in crate::compositor) use xdg_lifecycle::*;
#[allow(unused_imports)]
pub(in crate::compositor) use xwayland_mode::*;
#[allow(unused_imports)]
pub(in crate::compositor) use xwayland_scene::*;
#[allow(unused_imports)]
pub(in crate::compositor) use xwayland_windows::*;

#[cfg(test)]
mod async_surface_lifetime_tests;
#[cfg(test)]
mod desktop_window_tests;
#[cfg(test)]
mod frame_tests;
#[cfg(test)]
mod presentation_clip_tests;
#[cfg(test)]
mod tiled_layout_tests;
#[cfg(test)]
mod window_close_animation_tests;
#[cfg(test)]
mod window_decoration_tests;
#[cfg(test)]
mod window_exit_physical_tests;
#[cfg(test)]
mod window_interaction_tests;
#[cfg(test)]
mod window_open_animation_tests;
#[cfg(test)]
mod xwayland_dnd_tests;
