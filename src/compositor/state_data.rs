#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{
    io,
    sync::{Arc, Mutex},
    time::Instant,
};

use wayland_protocols::xdg::shell::server::{xdg_popup, xdg_surface, xdg_toplevel};
use wayland_server::{
    Resource, WEnum,
    backend::{ClientId, ObjectId},
    protocol::{wl_buffer, wl_callback, wl_output, wl_surface},
};

use crate::compositor::state::PendingSurfacePacingState;
use crate::compositor::{
    DragSessionPhase, SurfaceOpaqueRect, SurfaceOpaqueRegion, SurfacePresentationState,
    XdgAssociationReservation,
};
use crate::effects::EffectCoverage;
use crate::render_backend::buffer::{
    BufferId, BufferSize, CommittedSurfaceBuffer, DmabufBufferHandle, DrmFormat,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CoreComplianceMetrics {
    pub protocol_errors_total: u64,
    pub lifecycle_compatibility_recoveries_total: u64,
    pub lifecycle_surface_destroy_with_role_total: u64,
    pub lifecycle_xdg_surface_destroy_with_role_total: u64,
    pub lifecycle_active_clipboard_source_reuse_total: u64,
    pub supported_request_unhandled_total: u64,
    pub client_state_leaks_detected: u64,
    pub xdg_same_role_reassociations_total: u64,
    pub xdg_cross_role_reassociation_rejections: u64,
    /// Compatibility tombstone for the removed standalone explicit-sync queue.
    pub xdg_role_destroyed_pending_commits_retired: u64,
    pub xdg_role_destroyed_pending_trees_retired: u64,
    pub xdg_role_destroyed_acquire_watches_cancelled: u64,
    pub xdg_reassociation_blocked_stale_unpublished_work: u64,
    pub surface_enter_events: u64,
    pub surface_leave_events: u64,
    pub broad_membership_reconciliations: u64,
    pub affected_root_membership_reconciliations: u64,
    pub membership_surfaces_inspected: u64,
    pub membership_noops: u64,
    pub active_root_scene_refreshes: u64,
    pub prevented_duplicate_root_refreshes: u64,
    pub preferred_scale_events: u64,
    pub preferred_transform_events: u64,
    pub dnd_sessions_started: u64,
    pub dnd_sessions_finished: u64,
    pub dnd_sessions_cancelled: u64,
    pub dnd_duplicate_terminal_attempts: u64,
    pub dnd_orphaned_resources_detected: u64,
    pub dnd_source_cancelled_events: u64,
    pub dnd_source_finished_events: u64,
    pub dnd_offer_action_events: u64,
    pub dnd_source_action_events: u64,
    pub(in crate::compositor) dnd_last_terminal_phase: Option<DragSessionPhase>,
    pub pointer_axis_frames: u64,
    pub surface_commit_buffer_rotations: u64,
    pub surface_commit_partial_damage_preserved: u64,
    pub surface_commit_empty_damage_preserved: u64,
    pub surface_commit_mapping_full_promotions: u64,
    pub surface_commit_stack_reorders: u64,
    pub surface_commit_stack_reorder_skips: u64,
    pub surface_commit_geometry_noops: u64,
    pub surface_commit_popup_topology_updates: u64,
    pub surface_commit_popup_pointer_refreshes: u64,
    pub layer_surface_arrangement_passes: u64,
    pub layer_surface_stack_reorder_passes: u64,
    pub layer_surface_keyboard_focus_recomputations: u64,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum UnhandledRequestClass {
    FutureVersionOrGeneratedNonExhaustive,
    SupportedButUnhandled,
}

impl CoreComplianceMetrics {
    pub(in crate::compositor) fn note_protocol_error(&mut self) {
        self.protocol_errors_total = self.protocol_errors_total.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_destroy_with_live_role(&mut self) {
        self.lifecycle_compatibility_recoveries_total = self
            .lifecycle_compatibility_recoveries_total
            .saturating_add(1);
        self.lifecycle_surface_destroy_with_role_total = self
            .lifecycle_surface_destroy_with_role_total
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_xdg_surface_destroy_with_live_role(&mut self) {
        self.lifecycle_compatibility_recoveries_total = self
            .lifecycle_compatibility_recoveries_total
            .saturating_add(1);
        self.lifecycle_xdg_surface_destroy_with_role_total = self
            .lifecycle_xdg_surface_destroy_with_role_total
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_active_clipboard_source_reuse(&mut self) {
        self.lifecycle_compatibility_recoveries_total = self
            .lifecycle_compatibility_recoveries_total
            .saturating_add(1);
        self.lifecycle_active_clipboard_source_reuse_total = self
            .lifecycle_active_clipboard_source_reuse_total
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_unhandled_request(
        &mut self,
        interface: &str,
        version: u32,
        class: UnhandledRequestClass,
    ) {
        match class {
            UnhandledRequestClass::FutureVersionOrGeneratedNonExhaustive => {}
            UnhandledRequestClass::SupportedButUnhandled => {
                eprintln!(
                    "oblivion-one compliance: supported request unhandled interface={interface} version={version}"
                );
                self.note_unhandled_supported_request();
            }
        }
    }

    pub(in crate::compositor) fn note_unhandled_supported_request(&mut self) {
        self.supported_request_unhandled_total =
            self.supported_request_unhandled_total.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_buffer_rotation(&mut self) {
        self.surface_commit_buffer_rotations =
            self.surface_commit_buffer_rotations.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_partial_damage_preserved(&mut self) {
        self.surface_commit_partial_damage_preserved = self
            .surface_commit_partial_damage_preserved
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_empty_damage_preserved(&mut self) {
        self.surface_commit_empty_damage_preserved =
            self.surface_commit_empty_damage_preserved.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_mapping_full_promotion(&mut self) {
        self.surface_commit_mapping_full_promotions = self
            .surface_commit_mapping_full_promotions
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_stack_reorder(&mut self) {
        self.surface_commit_stack_reorders = self.surface_commit_stack_reorders.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_stack_reorder_skip(&mut self) {
        self.surface_commit_stack_reorder_skips =
            self.surface_commit_stack_reorder_skips.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_geometry_noop(&mut self) {
        self.surface_commit_geometry_noops = self.surface_commit_geometry_noops.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_popup_topology_update(&mut self) {
        self.surface_commit_popup_topology_updates =
            self.surface_commit_popup_topology_updates.saturating_add(1);
    }

    pub(in crate::compositor) fn note_surface_commit_popup_pointer_refresh(&mut self) {
        self.surface_commit_popup_pointer_refreshes = self
            .surface_commit_popup_pointer_refreshes
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_layer_surface_arrangement_pass(&mut self) {
        self.layer_surface_arrangement_passes =
            self.layer_surface_arrangement_passes.saturating_add(1);
    }

    pub(in crate::compositor) fn note_layer_surface_stack_reorder_pass(&mut self) {
        self.layer_surface_stack_reorder_passes =
            self.layer_surface_stack_reorder_passes.saturating_add(1);
    }

    pub(in crate::compositor) fn note_layer_surface_keyboard_focus_recomputation(&mut self) {
        self.layer_surface_keyboard_focus_recomputations = self
            .layer_surface_keyboard_focus_recomputations
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_xdg_same_role_reassociation(&mut self) {
        self.xdg_same_role_reassociations_total =
            self.xdg_same_role_reassociations_total.saturating_add(1);
    }

    pub(in crate::compositor) fn note_xdg_cross_role_reassociation_rejection(&mut self) {
        self.xdg_cross_role_reassociation_rejections = self
            .xdg_cross_role_reassociation_rejections
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_xdg_role_destroyed_pending_commits_retired(
        &mut self,
        count: usize,
    ) {
        self.xdg_role_destroyed_pending_commits_retired = self
            .xdg_role_destroyed_pending_commits_retired
            .saturating_add(count as u64);
    }

    pub(in crate::compositor) fn note_xdg_role_destroyed_pending_trees_retired(
        &mut self,
        count: usize,
    ) {
        self.xdg_role_destroyed_pending_trees_retired = self
            .xdg_role_destroyed_pending_trees_retired
            .saturating_add(count as u64);
    }

    pub(in crate::compositor) fn note_xdg_role_destroyed_acquire_watches_cancelled(
        &mut self,
        count: usize,
    ) {
        self.xdg_role_destroyed_acquire_watches_cancelled = self
            .xdg_role_destroyed_acquire_watches_cancelled
            .saturating_add(count as u64);
    }

    pub(in crate::compositor) fn note_xdg_reassociation_blocked_stale_unpublished_work(&mut self) {
        self.xdg_reassociation_blocked_stale_unpublished_work = self
            .xdg_reassociation_blocked_stale_unpublished_work
            .saturating_add(1);
    }

    pub(in crate::compositor) fn note_dnd_duplicate_terminal_attempt(&mut self) {
        self.dnd_duplicate_terminal_attempts =
            self.dnd_duplicate_terminal_attempts.saturating_add(1);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ShmBufferLifetimeMetrics {
    pub shm_materializations_total: u64,
    pub shm_materialization_failures_total: u64,
    pub shm_releases_after_materialization_total: u64,
    pub shm_releases_deferred_unmaterialized_total: u64,
    pub shm_releases_superseded_without_read_total: u64,
    pub shm_copy_to_release_us: u64,
    pub presentation_bound_shm_release_total: u64,
    pub released_shm_backing_read_attempts_total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportSourceRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ViewportSourceRect {
    pub(in crate::compositor) fn new(x: f64, y: f64, width: f64, height: f64) -> Option<Self> {
        (x >= 0.0 && y >= 0.0 && width > 0.0 && height > 0.0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(in crate::compositor) struct SurfaceViewportCommit {
    pub(in crate::compositor) source: Option<ViewportSourceRect>,
    pub(in crate::compositor) destination: Option<BufferSize>,
}

impl SurfaceViewportCommit {
    pub(super) fn apply_change(self, change: PendingViewportChange) -> Self {
        Self {
            source: change.source.unwrap_or(self.source),
            destination: change.destination.unwrap_or(self.destination),
        }
    }

    pub(super) fn validate_viewport_state_without_buffer(self) -> Result<(), SurfaceMappingError> {
        SurfaceBufferMapping::validate_viewport_state_without_buffer(
            self.source.map(|source| {
                SurfaceGeometryRect::new(source.x, source.y, source.width, source.height)
            }),
            self.destination,
        )
    }

    pub(super) fn surface_size_for_buffer_size(
        self,
        buffer_size: BufferSize,
        buffer_scale: u32,
        buffer_transform: wl_output::Transform,
    ) -> Result<BufferSize, SurfaceMappingError> {
        surface_size_for_state_with_buffer_size(buffer_size, self, buffer_scale, buffer_transform)
    }
}

/// The complete effective mapping of the pixels retained by a surface.
///
/// This is deliberately a value rather than a collection of optional deltas,
/// so validation and pending-buffer preparation share one derived mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::compositor) struct SurfaceContentMapping {
    pub(in crate::compositor) x: i32,
    pub(in crate::compositor) y: i32,
    pub(in crate::compositor) surface_size: BufferSize,
    pub(in crate::compositor) buffer_scale: u32,
    pub(in crate::compositor) buffer_transform: wl_output::Transform,
    pub(in crate::compositor) viewport_source: Option<ViewportSourceRect>,
    pub(in crate::compositor) viewport_destination: Option<BufferSize>,
}

use super::geometry::{SurfaceBufferMapping, SurfaceGeometryRect, SurfaceMappingError};
use super::{
    RenderableSurface, RenderableSurfaceDamage, SurfaceCommitSequence, SurfaceDamageRect,
    SurfacePlacement, SurfaceRenderBackend,
    dmabuf::DmabufBufferData,
    explicit_sync::{ExplicitSyncPoint, SyncobjSurfaceState},
    interaction::ResizeCommitSnapshot,
    popup::XdgPositionerState,
    same_buffer_resource,
    shm::{ShmBufferData, invalid_shm_buffer},
};
use crate::compositor::{WindowConstraints, WindowId};
use wayland_protocols::wp::viewporter::server::wp_viewport;

pub(super) type ToplevelSizeConstraints = WindowConstraints;

#[derive(Debug, Clone)]
pub(super) struct XdgToplevelRole {
    pub(super) window_id: WindowId,
    pub(super) xdg_surface: xdg_surface::XdgSurface,
    pub(super) toplevel: xdg_toplevel::XdgToplevel,
    pub(super) pending_constraints: Option<ToplevelSizeConstraints>,
    pub(super) wm_capabilities_sent: bool,
}

pub(super) type ToplevelSurface = XdgToplevelRole;

#[derive(Debug, Clone)]
pub(super) struct PopupSurface {
    pub(super) parent_surface_id: Option<u32>,
    pub(super) xdg_surface: xdg_surface::XdgSurface,
    pub(super) popup: xdg_popup::XdgPopup,
    pub(super) positioner: XdgPositionerState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PopupOwner {
    Toplevel(u32),
    LayerSurface(u32),
    Popup(u32),
}

impl PopupOwner {
    pub(super) const fn surface_id(self) -> u32 {
        match self {
            Self::Toplevel(surface_id)
            | Self::LayerSurface(surface_id)
            | Self::Popup(surface_id) => surface_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PopupLifecycle {
    Alive,
    Inert,
    Destroyed,
}

#[derive(Debug, Clone)]
pub(super) struct PopupNode {
    pub(super) owner_root_id: u32,
    pub(super) parent: PopupOwner,
    pub(super) children: Vec<u32>,
    pub(super) lifecycle: PopupLifecycle,
    pub(super) mapped: bool,
    pub(super) configured: bool,
    pub(super) popup_done_sent: bool,
    pub(super) grab_generation: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct PopupGrab {
    pub(super) owner_client: ClientId,
    pub(super) owner_root_id: u32,
    pub(super) tree_root_popup_id: u32,
    pub(super) focused_popup_id: u32,
    pub(super) serial: u32,
    pub(super) generation: u64,
}

#[derive(Debug, Clone)]
pub(super) struct PendingActivationToken {
    pub(super) client_id: ClientId,
    pub(super) serial: Option<u32>,
    pub(super) surface_id: Option<u32>,
    pub(super) app_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ActivationTokenState {
    pub(super) client_id: ClientId,
    pub(super) serial: Option<u32>,
    pub(super) surface_id: Option<u32>,
    pub(super) app_id: Option<String>,
    pub(super) generation: u64,
    pub(super) issued_at: Instant,
    /// Whether the issuing client owned the focused surface (or nothing was focused) when it
    /// committed the token. Serial-less tokens may only move focus then.
    pub(super) issuer_focused: bool,
}

#[derive(Debug, Clone)]
pub(super) struct LayerSurfaceData {
    pub(super) surface: wl_surface::WlSurface,
}

#[derive(Debug, Default)]
pub(super) struct SurfaceData {
    surface_id: u32,
    pending_buffer: Mutex<Option<PendingSurfaceAttachment>>,
    pending_offset: Mutex<Option<(i32, i32)>>,
    pending_surface_damage: Mutex<Vec<PendingSurfaceDamageRect>>,
    pending_buffer_damage: Mutex<Vec<PendingBufferDamageRect>>,
    frame_callbacks: Mutex<Vec<wl_callback::WlCallback>>,
    release_callbacks: Mutex<Vec<wl_callback::WlCallback>>,
    explicit_sync: Mutex<Option<Arc<SyncobjSurfaceState>>>,
    pub(super) pending_pacing: Mutex<PendingSurfacePacingState>,
    pub(super) presentation: Mutex<SurfacePresentationState>,
    viewport: Mutex<SurfaceViewportState>,
    viewport_resource: Mutex<Option<wp_viewport::WpViewport>>,
    viewport_error_owner: Mutex<Option<wp_viewport::WpViewport>>,
    buffer_scale: Mutex<SurfaceBufferScaleState>,
    buffer_transform: Mutex<SurfaceBufferTransformState>,
    input_region: Mutex<SurfaceInputRegionState>,
    opaque_region: Mutex<SurfaceInputRegionState>,
    pub(super) alpha_modifier: Mutex<SurfaceAlphaModifierState>,
    pub(super) color_representation:
        std::sync::OnceLock<Mutex<super::color_representation::ColorRepresentationState>>,
    pub(super) submitted_color_format: std::sync::atomic::AtomicU8,
    pub(super) image_color: std::sync::OnceLock<Mutex<super::color::SurfaceColorState>>,
    background_effect: Mutex<BackgroundEffectState>,
    background_effect_coverage: Mutex<BackgroundEffectCoverageState>,
}

#[derive(Debug)]
pub(super) struct SurfaceAlphaModifierState {
    pub(super) owner: Option<ObjectId>,
    pub(super) pending: Option<u32>,
    pub(super) committed: u32,
}

impl Default for SurfaceAlphaModifierState {
    fn default() -> Self {
        Self {
            owner: None,
            pending: None,
            committed: u32::MAX,
        }
    }
}

#[cfg(test)]
static INPUT_REGION_SNAPSHOT_LOCK_COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
pub(super) struct PendingSurfaceDamage {
    pub(super) damage: RenderableSurfaceDamage,
}

impl PendingSurfaceDamage {
    pub(super) fn explicit(self) -> Option<RenderableSurfaceDamage> {
        (!self.damage.is_empty()).then_some(self.damage)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingDamageRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl PendingDamageRect {
    const fn new(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Self {
            x,
            y,
            width,
            height,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingSurfaceDamageRect(PendingDamageRect);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingBufferDamageRect(PendingDamageRect);

impl SurfaceData {
    pub(super) fn new(surface_id: u32) -> Self {
        Self {
            surface_id,
            ..Self::default()
        }
    }

    pub(super) const fn surface_id(&self) -> u32 {
        self.surface_id
    }

    pub(super) fn set_pending(&self, buffer: Option<wl_buffer::WlBuffer>, x: i32, y: i32) {
        let pending = match buffer {
            Some(resource) => {
                if let Some(data) = resource.data::<ShmBufferData>().cloned() {
                    Some(PendingSurfaceAttachment::Buffer(PendingSurfaceBuffer {
                        alpha_multiplier: u32::MAX,
                        color_conversion: None,
                        rgb_transfer: Default::default(),
                        resource,
                        data: PendingBufferData::Shm(data),
                        x,
                        y,
                        explicit_release: None,
                        release_callbacks: BufferReleaseCallbacks::default(),
                        surface_size: None,
                        viewport_source: None,
                        viewport_destination: None,
                        buffer_scale: 1,
                        commit_sequence: SurfaceCommitSequence::initial(),
                        resize_commit: None,
                        resize_capture_finalized: false,
                        buffer_transform: wl_output::Transform::Normal,
                        opaque_region: SurfaceOpaqueRegion::None,
                    }))
                } else {
                    resource.data::<DmabufBufferData>().cloned().map(|data| {
                        PendingSurfaceAttachment::Buffer(PendingSurfaceBuffer {
                            alpha_multiplier: u32::MAX,
                            color_conversion: None,
                        rgb_transfer: Default::default(),
                            resource,
                            data: PendingBufferData::Dmabuf(data),
                            x,
                            y,
                            explicit_release: None,
                            release_callbacks: BufferReleaseCallbacks::default(),
                            surface_size: None,
                            viewport_source: None,
                            viewport_destination: None,
                            buffer_scale: 1,
                            commit_sequence: SurfaceCommitSequence::initial(),
                            resize_commit: None,
                            resize_capture_finalized: false,
                            buffer_transform: wl_output::Transform::Normal,
                            opaque_region: SurfaceOpaqueRegion::None,
                        })
                    })
                }
            }
            None => Some(PendingSurfaceAttachment::RemoveContent),
        };

        if let Ok(mut guard) = self.pending_buffer.lock() {
            *guard = pending;
        }
    }

    pub(super) fn has_pending_buffer(&self) -> bool {
        self.pending_buffer
            .lock()
            .ok()
            .is_some_and(|pending| pending.is_some())
    }

    pub(super) fn take_pending(&self) -> Option<PendingSurfaceAttachment> {
        self.pending_buffer.lock().ok()?.take()
    }

    pub(super) fn set_pending_offset(&self, x: i32, y: i32) {
        if let Ok(mut guard) = self.pending_offset.lock() {
            *guard = Some((x, y));
        }
    }

    pub(super) fn take_pending_offset(&self) -> Option<(i32, i32)> {
        self.pending_offset.lock().ok()?.take()
    }

    pub(super) fn push_surface_damage(&self, x: i32, y: i32, width: i32, height: i32) {
        let Some(rect) = PendingDamageRect::new(x, y, width, height) else {
            return;
        };
        if let Ok(mut damage) = self.pending_surface_damage.lock() {
            damage.push(PendingSurfaceDamageRect(rect));
        }
    }

    pub(super) fn push_buffer_damage(&self, x: i32, y: i32, width: i32, height: i32) {
        let Some(rect) = PendingDamageRect::new(x, y, width, height) else {
            return;
        };
        if let Ok(mut damage) = self.pending_buffer_damage.lock() {
            damage.push(PendingBufferDamageRect(rect));
        }
    }

    pub(super) fn take_damage(
        &self,
        buffer_size: Option<BufferSize>,
        buffer_scale: u32,
        viewport: SurfaceViewportCommit,
        buffer_transform: wl_output::Transform,
    ) -> PendingSurfaceDamage {
        let surface_rects = self
            .pending_surface_damage
            .lock()
            .map(|mut damage| damage.drain(..).collect())
            .unwrap_or_else(|_| Vec::new());
        let buffer_rects = self
            .pending_buffer_damage
            .lock()
            .map(|mut damage| damage.drain(..).collect())
            .unwrap_or_else(|_| Vec::new());
        let damage = convert_pending_damage(
            surface_rects,
            buffer_rects,
            buffer_size,
            buffer_scale,
            viewport,
            buffer_transform,
        );
        PendingSurfaceDamage { damage }
    }

    pub(super) fn push_frame_callback(&self, callback: wl_callback::WlCallback) {
        if let Ok(mut callbacks) = self.frame_callbacks.lock() {
            callbacks.push(callback);
        }
    }

    pub(super) fn push_release_callback(&self, callback: wl_callback::WlCallback) {
        if let Ok(mut callbacks) = self.release_callbacks.lock() {
            callbacks.push(callback);
        }
    }

    pub(super) fn take_release_callbacks(&self) -> Vec<wl_callback::WlCallback> {
        self.release_callbacks
            .lock()
            .map(|mut callbacks| std::mem::take(&mut *callbacks))
            .unwrap_or_default()
    }

    pub(super) fn take_frame_callbacks(&self) -> Vec<wl_callback::WlCallback> {
        self.frame_callbacks
            .lock()
            .map(|mut callbacks| callbacks.drain(..).collect())
            .unwrap_or_default()
    }

    pub(super) fn attach_explicit_sync(&self, state: Arc<SyncobjSurfaceState>) -> bool {
        let Ok(mut explicit_sync) = self.explicit_sync.lock() else {
            return false;
        };
        if explicit_sync
            .as_ref()
            .is_some_and(|existing| existing.resource_is_alive())
        {
            return false;
        }
        *explicit_sync = Some(state);
        true
    }

    pub(super) fn explicit_sync(&self) -> Option<Arc<SyncobjSurfaceState>> {
        self.explicit_sync
            .lock()
            .ok()
            .and_then(|state| state.as_ref().cloned())
            .filter(|state| state.resource_is_alive())
    }

    pub(super) fn set_pending_viewport_destination(&self, destination: Option<BufferSize>) {
        if let Ok(mut viewport) = self.viewport.lock() {
            viewport.pending_destination = Some(destination);
        }
    }

    pub(super) fn register_viewport_resource(&self, resource: wp_viewport::WpViewport) -> bool {
        let Ok(mut current) = self.viewport_resource.lock() else {
            return false;
        };
        if current.as_ref().is_some_and(Resource::is_alive) {
            return false;
        }
        *current = Some(resource);
        true
    }

    pub(super) fn clear_viewport_resource(&self, resource_id: u32) {
        if let Ok(mut current) = self.viewport_resource.lock()
            && current
                .as_ref()
                .is_some_and(|resource| resource.id().protocol_id() == resource_id)
        {
            *current = None;
        }
    }

    pub(super) fn viewport_resource(&self) -> Option<wp_viewport::WpViewport> {
        self.viewport_resource
            .lock()
            .ok()
            .and_then(|resource| resource.as_ref().cloned())
            .filter(Resource::is_alive)
    }

    pub(super) fn committed_viewport_error_owner(&self) -> Option<wp_viewport::WpViewport> {
        self.viewport_error_owner
            .lock()
            .ok()
            .and_then(|owner| owner.as_ref().cloned())
    }

    pub(super) fn set_pending_viewport_source(&self, source: Option<ViewportSourceRect>) {
        if let Ok(mut viewport) = self.viewport.lock() {
            viewport.pending_source = Some(source);
        }
    }

    pub(super) fn take_pending_viewport(&self) -> PendingViewportChange {
        self.viewport
            .lock()
            .map(|mut viewport| PendingViewportChange {
                source: viewport.pending_source.take(),
                destination: viewport.pending_destination.take(),
            })
            .unwrap_or_default()
    }

    pub(super) fn apply_viewport_change_with_owner(
        &self,
        change: PendingViewportChange,
        owner: Option<wp_viewport::WpViewport>,
    ) -> SurfaceViewportCommit {
        if change.source.is_some()
            && let Ok(mut viewport_error_owner) = self.viewport_error_owner.lock()
        {
            *viewport_error_owner = owner;
        }
        self.viewport
            .lock()
            .map(|mut viewport| {
                if let Some(source) = change.source {
                    viewport.source = source;
                }
                if let Some(destination) = change.destination {
                    viewport.destination = destination;
                }
                SurfaceViewportCommit {
                    source: viewport.source,
                    destination: viewport.destination,
                }
            })
            .unwrap_or_default()
    }

    pub(super) fn viewport_for_change(
        &self,
        change: PendingViewportChange,
    ) -> SurfaceViewportCommit {
        self.viewport
            .lock()
            .map(|viewport| SurfaceViewportCommit {
                source: change.source.unwrap_or(viewport.source),
                destination: change.destination.unwrap_or(viewport.destination),
            })
            .unwrap_or_default()
    }

    pub(super) fn set_pending_buffer_scale(&self, scale: u32) {
        if let Ok(mut buffer_scale) = self.buffer_scale.lock() {
            buffer_scale.pending = Some(scale.max(1));
        }
    }

    pub(super) fn set_pending_buffer_transform(&self, transform: wl_output::Transform) {
        if let Ok(mut state) = self.buffer_transform.lock() {
            state.pending = Some(transform);
        }
    }

    pub(super) fn take_pending_buffer_transform(&self) -> Option<wl_output::Transform> {
        self.buffer_transform
            .lock()
            .ok()
            .and_then(|mut state| state.pending.take())
    }

    pub(super) fn buffer_transform_for_change(
        &self,
        transform: Option<wl_output::Transform>,
    ) -> wl_output::Transform {
        transform.unwrap_or_else(|| {
            self.buffer_transform
                .lock()
                .map(|state| state.committed)
                .unwrap_or(wl_output::Transform::Normal)
        })
    }

    pub(super) fn apply_buffer_transform_change(
        &self,
        transform: Option<wl_output::Transform>,
    ) -> wl_output::Transform {
        self.buffer_transform
            .lock()
            .map(|mut state| {
                if let Some(transform) = transform {
                    state.committed = transform;
                }
                state.committed
            })
            .unwrap_or(wl_output::Transform::Normal)
    }

    pub(super) fn take_pending_buffer_scale(&self) -> Option<u32> {
        self.buffer_scale
            .lock()
            .ok()
            .and_then(|mut buffer_scale| buffer_scale.pending.take())
    }

    pub(super) fn apply_buffer_scale_change(&self, scale: Option<u32>) -> u32 {
        self.buffer_scale
            .lock()
            .map(|mut buffer_scale| {
                if let Some(scale) = scale {
                    buffer_scale.committed = scale.max(1);
                }
                buffer_scale.committed
            })
            .unwrap_or(1)
    }

    pub(super) fn buffer_scale_for_change(&self, scale: Option<u32>) -> u32 {
        scale.unwrap_or_else(|| {
            self.buffer_scale
                .lock()
                .map(|buffer_scale| buffer_scale.committed)
                .unwrap_or(1)
        })
    }

    pub(super) fn set_pending_input_region(&self, region: SurfaceInputRegion) {
        if let Ok(mut state) = self.input_region.lock() {
            state.pending = Some(region);
        }
    }

    pub(super) fn set_pending_opaque_region(&self, region: SurfaceInputRegion) {
        if let Ok(mut state) = self.opaque_region.lock() {
            state.pending = Some(region);
        }
    }

    pub(super) fn set_pending_background_effect(&self, region: BackgroundEffectRegion) {
        if let Ok(mut state) = self.background_effect.lock() {
            state.pending = Some(region);
        }
    }

    pub(super) fn clear_pending_background_effect(&self) {
        self.set_pending_background_effect(BackgroundEffectRegion::default());
    }

    pub(super) fn take_pending_background_effect(&self) -> Option<BackgroundEffectRegion> {
        self.background_effect
            .lock()
            .ok()
            .and_then(|mut state| state.pending.take())
    }

    pub(super) fn apply_background_effect_change(
        &self,
        pending: Option<BackgroundEffectRegion>,
    ) -> bool {
        let Ok(mut state) = self.background_effect.lock() else {
            return false;
        };
        let Some(pending) = pending else {
            return false;
        };
        let changed = state.committed != pending;
        state.committed = pending;
        changed
    }

    pub(super) fn committed_background_effect(&self) -> BackgroundEffectRegion {
        self.background_effect
            .lock()
            .map(|state| state.committed.clone())
            .unwrap_or_default()
    }

    pub(super) fn update_pending_background_effect_coverage(
        &self,
        update: impl FnOnce(&mut Option<EffectCoverage>),
    ) {
        let Ok(mut state) = self.background_effect_coverage.lock() else {
            return;
        };
        let mut coverage = state
            .pending
            .clone()
            .unwrap_or_else(|| state.committed.clone());
        update(&mut coverage);
        if coverage
            .as_ref()
            .is_some_and(|coverage| !coverage.is_enabled())
        {
            coverage = None;
        }
        state.pending = Some(coverage);
    }

    pub(super) fn set_pending_background_effect_coverage(&self, coverage: Option<EffectCoverage>) {
        if let Ok(mut state) = self.background_effect_coverage.lock() {
            state.pending = Some(coverage);
        }
    }

    pub(super) fn take_pending_background_effect_coverage(&self) -> Option<Option<EffectCoverage>> {
        self.background_effect_coverage
            .lock()
            .ok()
            .and_then(|mut state| state.pending.take())
    }

    pub(super) fn apply_background_effect_coverage_change(
        &self,
        pending: Option<Option<EffectCoverage>>,
    ) -> bool {
        let Ok(mut state) = self.background_effect_coverage.lock() else {
            return false;
        };
        let Some(pending) = pending else {
            return false;
        };
        let changed = state.committed != pending;
        state.committed = pending;
        changed
    }

    pub(super) fn committed_background_effect_coverage(&self) -> Option<EffectCoverage> {
        self.background_effect_coverage
            .lock()
            .ok()
            .and_then(|state| state.committed.clone())
    }

    pub(super) fn take_pending_alpha_multiplier(&self) -> Option<u32> {
        self.alpha_modifier
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .take()
    }

    pub(super) fn apply_alpha_multiplier(&self, pending: Option<u32>) -> (u32, bool) {
        let mut state = self
            .alpha_modifier
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let previous = state.committed;
        if let Some(value) = pending {
            state.committed = value;
        }
        (state.committed, previous != state.committed)
    }

    pub(super) fn take_pending_opaque_region(&self) -> Option<SurfaceInputRegion> {
        self.opaque_region
            .lock()
            .ok()
            .and_then(|mut state| state.pending.take())
    }

    pub(super) fn apply_opaque_region_change(&self, pending: Option<SurfaceInputRegion>) -> bool {
        let Ok(mut state) = self.opaque_region.lock() else {
            return false;
        };
        let Some(pending) = pending else {
            return false;
        };
        let changed = state.committed != pending;
        state.committed = pending;
        changed
    }

    pub(super) fn opaque_region_for_surface_size(
        &self,
        width: u32,
        height: u32,
    ) -> SurfaceOpaqueRegion {
        let Ok(state) = self.opaque_region.lock() else {
            return SurfaceOpaqueRegion::None;
        };
        let SurfaceInputRegion::Custom(ops) = &state.committed else {
            return SurfaceOpaqueRegion::None;
        };
        let mut rects = Vec::new();
        for op in ops {
            let Some(rect) = clip_opaque_region_rect(op.rect(), width, height) else {
                continue;
            };
            match op {
                InputRegionOp::Add(_) => rects.push(rect),
                InputRegionOp::Subtract(_) => {
                    rects = rects
                        .into_iter()
                        .flat_map(|existing| subtract_opaque_rect(existing, rect))
                        .collect();
                }
            }
        }
        SurfaceOpaqueRegion::from_rects(rects, width, height)
    }

    pub(super) fn take_pending_input_region(&self) -> Option<SurfaceInputRegion> {
        self.input_region
            .lock()
            .ok()
            .and_then(|mut state| state.pending.take())
    }

    pub(super) fn apply_input_region_change(&self, pending: Option<SurfaceInputRegion>) -> bool {
        let Ok(mut state) = self.input_region.lock() else {
            return false;
        };
        let Some(pending) = pending else {
            return false;
        };
        let changed = state.committed != pending;
        state.committed = pending;
        changed
    }

    pub(super) fn committed_input_region_snapshot(&self) -> SurfaceInputRegion {
        #[cfg(test)]
        INPUT_REGION_SNAPSHOT_LOCK_COUNT.fetch_add(1, Ordering::Relaxed);
        self.input_region
            .lock()
            .map(|state| state.committed.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn reset_input_region_snapshot_lock_count() {
        INPUT_REGION_SNAPSHOT_LOCK_COUNT.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn input_region_snapshot_lock_count() -> usize {
        INPUT_REGION_SNAPSHOT_LOCK_COUNT.load(Ordering::Relaxed)
    }

    pub(super) fn input_region_contains(
        &self,
        surface_x: f64,
        surface_y: f64,
        surface_width: u32,
        surface_height: u32,
    ) -> bool {
        self.input_region
            .lock()
            .map(|state| {
                state
                    .committed
                    .contains(surface_x, surface_y, surface_width, surface_height)
            })
            .unwrap_or(true)
    }
}

fn convert_pending_damage(
    surface_rects: Vec<PendingSurfaceDamageRect>,
    buffer_rects: Vec<PendingBufferDamageRect>,
    buffer_size: Option<BufferSize>,
    buffer_scale: u32,
    viewport: SurfaceViewportCommit,
    buffer_transform: wl_output::Transform,
) -> RenderableSurfaceDamage {
    if surface_rects.is_empty() && buffer_rects.is_empty() {
        return RenderableSurfaceDamage::Empty;
    }
    let Some(buffer_size) = buffer_size else {
        return RenderableSurfaceDamage::Full;
    };
    let Ok(mapping) = SurfaceBufferMapping::new(
        buffer_size,
        buffer_scale,
        buffer_transform,
        viewport.source.map(|source| {
            SurfaceGeometryRect::new(source.x, source.y, source.width, source.height)
        }),
        viewport.destination,
    ) else {
        return RenderableSurfaceDamage::Full;
    };
    let mut converted = Vec::with_capacity(surface_rects.len() + buffer_rects.len());
    for PendingBufferDamageRect(rect) in buffer_rects {
        let Some(rect) = clip_pending_rect(rect, buffer_size.width, buffer_size.height) else {
            continue;
        };
        converted.push(rect);
    }
    for PendingSurfaceDamageRect(rect) in surface_rects {
        let Some(rect) = clip_pending_rect(
            rect,
            mapping.surface_extent().width,
            mapping.surface_extent().height,
        ) else {
            continue;
        };
        let mapped = mapping.map_surface_rect_to_buffer(rect);
        let Some(rect) = mapped else {
            return RenderableSurfaceDamage::Full;
        };
        if let Some(rect) = rect {
            converted.push(rect);
        }
    }
    RenderableSurfaceDamage::from_rects(converted)
        .normalized_for_surface(buffer_size.width, buffer_size.height)
}

fn clip_pending_rect(
    rect: PendingDamageRect,
    width: u32,
    height: u32,
) -> Option<SurfaceDamageRect> {
    let right = i64::from(rect.x).checked_add(i64::from(rect.width))?;
    let bottom = i64::from(rect.y).checked_add(i64::from(rect.height))?;
    clip_i64_rect(
        i64::from(rect.x),
        i64::from(rect.y),
        right,
        bottom,
        width,
        height,
    )
}

fn clip_i64_rect(
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
    width: u32,
    height: u32,
) -> Option<SurfaceDamageRect> {
    let left = left.clamp(0, i64::from(width));
    let top = top.clamp(0, i64::from(height));
    let right = right.clamp(0, i64::from(width));
    let bottom = bottom.clamp(0, i64::from(height));
    (right > left && bottom > top).then_some(SurfaceDamageRect {
        x: left as u32,
        y: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

#[derive(Debug, Default, Clone, Copy)]
struct SurfaceViewportState {
    source: Option<ViewportSourceRect>,
    destination: Option<BufferSize>,
    pending_source: Option<Option<ViewportSourceRect>>,
    pending_destination: Option<Option<BufferSize>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(super) struct PendingViewportChange {
    pub(super) source: Option<Option<ViewportSourceRect>>,
    pub(super) destination: Option<Option<BufferSize>>,
}

impl PendingViewportChange {
    pub(super) fn merge(&mut self, newer: Self) {
        if newer.source.is_some() {
            self.source = newer.source;
        }
        if newer.destination.is_some() {
            self.destination = newer.destination;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceBufferScaleState {
    committed: u32,
    pending: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceBufferTransformState {
    committed: wl_output::Transform,
    pending: Option<wl_output::Transform>,
}

impl Default for SurfaceBufferTransformState {
    fn default() -> Self {
        Self {
            committed: wl_output::Transform::Normal,
            pending: None,
        }
    }
}

#[cfg(test)]
mod damage_space_tests {
    use super::*;

    fn size(width: u32, height: u32) -> BufferSize {
        BufferSize::new(width, height).unwrap()
    }

    #[test]
    fn surface_and_buffer_damage_match_at_scale_one() {
        let surface = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(2, 3, 4, 5).unwrap(),
            )],
            Vec::new(),
            Some(size(20, 20)),
            1,
            SurfaceViewportCommit::default(),
            wl_output::Transform::Normal,
        );
        let buffer = convert_pending_damage(
            Vec::new(),
            vec![PendingBufferDamageRect(
                PendingDamageRect::new(2, 3, 4, 5).unwrap(),
            )],
            Some(size(20, 20)),
            1,
            SurfaceViewportCommit::default(),
            wl_output::Transform::Normal,
        );

        assert_eq!(surface, buffer);
    }

    #[test]
    fn surface_damage_uses_integer_buffer_scale() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(2, 3, 4, 5).unwrap(),
            )],
            Vec::new(),
            Some(size(40, 40)),
            2,
            SurfaceViewportCommit::default(),
            wl_output::Transform::Normal,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 4,
                y: 6,
                width: 8,
                height: 10,
            }])
        );
    }

    #[test]
    fn surface_damage_uses_supported_viewport_destination() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(5, 5, 10, 10).unwrap(),
            )],
            Vec::new(),
            Some(size(200, 100)),
            1,
            SurfaceViewportCommit {
                source: None,
                destination: Some(size(100, 50)),
            },
            wl_output::Transform::Normal,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 10,
                y: 10,
                width: 20,
                height: 20,
            }])
        );
    }

    #[test]
    fn surface_damage_with_viewport_source_maps_inside_source_region() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(0, 0, 200, 100).unwrap(),
            )],
            Vec::new(),
            Some(size(200, 100)),
            1,
            SurfaceViewportCommit {
                source: ViewportSourceRect::new(20.0, 10.0, 100.0, 50.0),
                destination: Some(size(400, 200)),
            },
            wl_output::Transform::Normal,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 20,
                y: 10,
                width: 50,
                height: 25,
            }])
        );
    }

    #[test]
    fn surface_damage_with_source_only_maps_inside_source_region() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(0, 0, 100, 50).unwrap(),
            )],
            Vec::new(),
            Some(size(200, 100)),
            1,
            SurfaceViewportCommit {
                source: ViewportSourceRect::new(20.0, 10.0, 100.0, 50.0),
                destination: None,
            },
            wl_output::Transform::Normal,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 20,
                y: 10,
                width: 100,
                height: 50,
            }])
        );
    }

    #[test]
    fn surface_damage_uses_transform_for_the_inverse_mapping() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(0, 0, 1, 1).unwrap(),
            )],
            Vec::new(),
            Some(size(3, 2)),
            1,
            SurfaceViewportCommit::default(),
            wl_output::Transform::_90,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 0,
                y: 1,
                width: 1,
                height: 1,
            }])
        );
    }

    #[test]
    fn buffer_damage_stays_raw_when_buffer_transform_changes() {
        let damage = convert_pending_damage(
            Vec::new(),
            vec![PendingBufferDamageRect(
                PendingDamageRect::new(0, 0, 1, 1).unwrap(),
            )],
            Some(size(3, 2)),
            1,
            SurfaceViewportCommit::default(),
            wl_output::Transform::_90,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }])
        );
    }

    #[test]
    fn scaled_source_damage_uses_post_scale_viewport_coordinates() {
        let damage = convert_pending_damage(
            vec![PendingSurfaceDamageRect(
                PendingDamageRect::new(0, 0, 50, 25).unwrap(),
            )],
            Vec::new(),
            Some(size(200, 100)),
            2,
            SurfaceViewportCommit {
                source: ViewportSourceRect::new(10.0, 5.0, 50.0, 25.0),
                destination: None,
            },
            wl_output::Transform::Normal,
        );

        assert_eq!(
            damage,
            RenderableSurfaceDamage::Partial(vec![SurfaceDamageRect {
                x: 20,
                y: 10,
                width: 100,
                height: 50,
            }])
        );
    }

    #[test]
    fn viewport_source_validation_uses_transformed_scaled_extent() {
        assert_eq!(
            surface_size_for_state_with_buffer_size(
                size(2, 4),
                SurfaceViewportCommit {
                    source: ViewportSourceRect::new(2.0, 0.0, 2.0, 2.0),
                    destination: None,
                },
                1,
                wl_output::Transform::_90,
            )
            .unwrap(),
            size(2, 2)
        );
        assert!(
            surface_size_for_state_with_buffer_size(
                size(4, 2),
                SurfaceViewportCommit {
                    source: ViewportSourceRect::new(0.0, 0.0, 2.0, 1.0),
                    destination: None,
                },
                2,
                wl_output::Transform::Normal,
            )
            .is_ok(),
        );
        assert!(
            surface_size_for_state_with_buffer_size(
                size(2, 4),
                SurfaceViewportCommit {
                    source: ViewportSourceRect::new(2.01, 0.0, 2.0, 2.0),
                    destination: None,
                },
                1,
                wl_output::Transform::_90,
            )
            .is_err(),
        );
    }

    #[test]
    fn combined_damage_clips_every_buffer_edge() {
        let damage = convert_pending_damage(
            Vec::new(),
            vec![
                PendingBufferDamageRect(PendingDamageRect::new(-2, 2, 4, 3).unwrap()),
                PendingBufferDamageRect(PendingDamageRect::new(8, 2, 4, 3).unwrap()),
                PendingBufferDamageRect(PendingDamageRect::new(2, -2, 3, 4).unwrap()),
                PendingBufferDamageRect(PendingDamageRect::new(2, 8, 3, 4).unwrap()),
            ],
            Some(size(10, 10)),
            1,
            SurfaceViewportCommit::default(),
            wl_output::Transform::Normal,
        );

        assert_eq!(damage.clipped_rects(10, 10).len(), 4);
    }

    #[test]
    fn missing_mapping_falls_back_to_full_and_no_requests_stay_empty() {
        assert_eq!(
            convert_pending_damage(
                Vec::new(),
                Vec::new(),
                None,
                1,
                SurfaceViewportCommit::default(),
                wl_output::Transform::Normal
            ),
            RenderableSurfaceDamage::Empty
        );
        assert_eq!(
            convert_pending_damage(
                vec![PendingSurfaceDamageRect(
                    PendingDamageRect::new(0, 0, 1, 1).unwrap(),
                )],
                Vec::new(),
                None,
                1,
                SurfaceViewportCommit::default(),
                wl_output::Transform::Normal,
            ),
            RenderableSurfaceDamage::Full
        );
    }
}

impl Default for SurfaceBufferScaleState {
    fn default() -> Self {
        Self {
            committed: 1,
            pending: None,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SurfaceInputRegionState {
    committed: SurfaceInputRegion,
    pending: Option<SurfaceInputRegion>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct BackgroundEffectState {
    committed: BackgroundEffectRegion,
    pending: Option<BackgroundEffectRegion>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct BackgroundEffectCoverageState {
    committed: Option<EffectCoverage>,
    /// Outer `None` means unchanged; `Some(None)` is a commit-bound clear.
    pending: Option<Option<EffectCoverage>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct BackgroundEffectRegion {
    ops: Vec<InputRegionOp>,
}

impl BackgroundEffectRegion {
    pub(super) fn from_surface_input_region(region: SurfaceInputRegion) -> Self {
        match region {
            SurfaceInputRegion::Default => Self::default(),
            SurfaceInputRegion::Custom(ops) => Self { ops },
        }
    }

    pub(in crate::compositor) fn ops(&self) -> &[InputRegionOp] {
        &self.ops
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) enum SurfaceInputRegion {
    #[default]
    Default,
    Custom(Vec<InputRegionOp>),
}

impl SurfaceInputRegion {
    pub(super) fn contains(
        &self,
        surface_x: f64,
        surface_y: f64,
        surface_width: u32,
        surface_height: u32,
    ) -> bool {
        match self {
            Self::Default => {
                surface_x >= 0.0
                    && surface_y >= 0.0
                    && surface_x < f64::from(surface_width)
                    && surface_y < f64::from(surface_height)
            }
            Self::Custom(ops) => {
                let mut contains = false;
                for op in ops {
                    match op {
                        InputRegionOp::Add(rect) if rect.contains(surface_x, surface_y) => {
                            contains = true;
                        }
                        InputRegionOp::Subtract(rect) if rect.contains(surface_x, surface_y) => {
                            contains = false;
                        }
                        _ => {}
                    }
                }
                contains
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct RegionData {
    ops: Arc<Mutex<Vec<InputRegionOp>>>,
}

impl RegionData {
    pub(super) fn snapshot(&self) -> SurfaceInputRegion {
        SurfaceInputRegion::Custom(self.ops.lock().map(|ops| ops.clone()).unwrap_or_default())
    }

    pub(super) fn push(&self, op: InputRegionOp) {
        if let Ok(mut ops) = self.ops.lock() {
            ops.push(op);
        }
    }
}

impl Default for RegionData {
    fn default() -> Self {
        Self {
            ops: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InputRegionOp {
    Add(InputRegionRect),
    Subtract(InputRegionRect),
}

impl InputRegionOp {
    pub(super) const fn rect(self) -> InputRegionRect {
        match self {
            Self::Add(rect) | Self::Subtract(rect) => rect,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct InputRegionRect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl InputRegionRect {
    pub(super) const fn new(x: i32, y: i32, width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Self {
            x,
            y,
            width,
            height,
        })
    }

    fn contains(self, surface_x: f64, surface_y: f64) -> bool {
        let right = i64::from(self.x).saturating_add(i64::from(self.width));
        let bottom = i64::from(self.y).saturating_add(i64::from(self.height));
        surface_x >= f64::from(self.x)
            && surface_y >= f64::from(self.y)
            && surface_x < right as f64
            && surface_y < bottom as f64
    }

    pub(super) const fn coordinates(self) -> (i32, i32, i32, i32) {
        (self.x, self.y, self.width, self.height)
    }
}

fn clip_opaque_region_rect(
    rect: InputRegionRect,
    surface_width: u32,
    surface_height: u32,
) -> Option<SurfaceOpaqueRect> {
    let left = i64::from(rect.x).max(0);
    let top = i64::from(rect.y).max(0);
    let right = i64::from(rect.x)
        .saturating_add(i64::from(rect.width))
        .min(i64::from(surface_width));
    let bottom = i64::from(rect.y)
        .saturating_add(i64::from(rect.height))
        .min(i64::from(surface_height));
    let width = u32::try_from(right.saturating_sub(left)).ok()?;
    let height = u32::try_from(bottom.saturating_sub(top)).ok()?;
    SurfaceOpaqueRect::new(
        i32::try_from(left).ok()?,
        i32::try_from(top).ok()?,
        width,
        height,
    )
}

fn subtract_opaque_rect(
    source: SurfaceOpaqueRect,
    excluded: SurfaceOpaqueRect,
) -> Vec<SurfaceOpaqueRect> {
    let source_left = i64::from(source.x);
    let source_top = i64::from(source.y);
    let source_right = source_left.saturating_add(i64::from(source.width));
    let source_bottom = source_top.saturating_add(i64::from(source.height));
    let excluded_left = i64::from(excluded.x);
    let excluded_top = i64::from(excluded.y);
    let excluded_right = excluded_left.saturating_add(i64::from(excluded.width));
    let excluded_bottom = excluded_top.saturating_add(i64::from(excluded.height));
    let left = source_left.max(excluded_left);
    let top = source_top.max(excluded_top);
    let right = source_right.min(excluded_right);
    let bottom = source_bottom.min(excluded_bottom);
    if right <= left || bottom <= top {
        return vec![source];
    }

    let mut pieces = Vec::with_capacity(4);
    push_opaque_rect(&mut pieces, source_left, source_top, source_right, top);
    push_opaque_rect(
        &mut pieces,
        source_left,
        bottom,
        source_right,
        source_bottom,
    );
    push_opaque_rect(&mut pieces, source_left, top, left, bottom);
    push_opaque_rect(&mut pieces, right, top, source_right, bottom);
    pieces
}

fn push_opaque_rect(
    pieces: &mut Vec<SurfaceOpaqueRect>,
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
) {
    if right <= left || bottom <= top {
        return;
    }
    let Ok(width) = u32::try_from(right.saturating_sub(left)) else {
        return;
    };
    let Ok(height) = u32::try_from(bottom.saturating_sub(top)) else {
        return;
    };
    let (Ok(x), Ok(y)) = (i32::try_from(left), i32::try_from(top)) else {
        return;
    };
    if let Some(rect) = SurfaceOpaqueRect::new(x, y, width, height) {
        pieces.push(rect);
    }
}

/// Per-content-update `wl_surface.get_release` callbacks. The slot is shared
/// between clones of a [`PendingSurfaceBuffer`]; `take` empties it for all of
/// them so the callbacks reach the release registry exactly once.
#[derive(Debug, Clone, Default)]
pub(super) struct BufferReleaseCallbacks(Option<Arc<Mutex<Vec<wl_callback::WlCallback>>>>);

impl BufferReleaseCallbacks {
    pub(super) fn new(callbacks: Vec<wl_callback::WlCallback>) -> Self {
        if callbacks.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::new(Mutex::new(callbacks))))
        }
    }

    pub(super) fn take(&self) -> Vec<wl_callback::WlCallback> {
        self.0
            .as_ref()
            .and_then(|slot| slot.lock().ok().map(|mut v| std::mem::take(&mut *v)))
            .unwrap_or_default()
    }
}

/// Release token a `wl_surface.get_release` callback waits for: the plain
/// `wl_buffer` release, or one explicit-sync release point of that buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BufferReleaseCallbackKey {
    Buffer(BufferId),
    ExplicitSync(BufferId, u64, u64),
}

impl BufferReleaseCallbackKey {
    pub(super) fn for_release(buffer_id: BufferId, release: &SurfaceBufferRelease) -> Self {
        match release {
            SurfaceBufferRelease::WlBuffer(_) => Self::Buffer(buffer_id),
            SurfaceBufferRelease::ExplicitSync(point) => {
                Self::ExplicitSync(buffer_id, point.timeline.import_identity(), point.point)
            }
        }
    }

    pub(super) fn for_pending(pending: &PendingSurfaceBuffer) -> Self {
        let buffer_id = pending.data.buffer_id();
        match pending.explicit_release.as_ref() {
            Some(point) => {
                Self::ExplicitSync(buffer_id, point.timeline.import_identity(), point.point)
            }
            None => Self::Buffer(buffer_id),
        }
    }

    pub(super) fn for_resource(buffer: &wl_buffer::WlBuffer) -> Option<Self> {
        if let Some(data) = buffer.data::<ShmBufferData>() {
            return Some(Self::Buffer(data.identity.id()));
        }
        buffer
            .data::<DmabufBufferData>()
            .map(|data| Self::Buffer(data.identity.id()))
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub(super) enum PendingSurfaceAttachment {
    Buffer(PendingSurfaceBuffer),
    RemoveContent,
}

#[derive(Debug, Clone)]
pub(super) struct PendingSurfaceBuffer {
    pub(super) alpha_multiplier: u32,
    pub(super) color_conversion: Option<crate::render_backend::yuv::Yuv420Conversion>,
    pub(super) rgb_transfer: crate::render_backend::buffer::SurfaceRgbTransfer,
    pub(super) resource: wl_buffer::WlBuffer,
    pub(super) data: PendingBufferData,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) explicit_release: Option<ExplicitSyncPoint>,
    /// wl_surface.get_release callbacks (v7) for the content update that
    /// carried this buffer. Shared by every clone of the pending buffer so
    /// the callbacks are adopted exactly once.
    pub(super) release_callbacks: BufferReleaseCallbacks,
    pub(super) surface_size: Option<BufferSize>,
    pub(super) viewport_source: Option<ViewportSourceRect>,
    pub(super) viewport_destination: Option<BufferSize>,
    pub(super) buffer_scale: u32,
    pub(super) commit_sequence: SurfaceCommitSequence,
    pub(super) resize_commit: Option<Box<ResizeCommitSnapshot>>,
    pub(super) resize_capture_finalized: bool,
    pub(super) buffer_transform: wl_output::Transform,
    pub(super) opaque_region: SurfaceOpaqueRegion,
}

#[derive(Debug, Clone)]
pub(in crate::compositor) struct MaterializedSurfaceBuffer {
    pub(super) alpha_multiplier: u32,
    pub(super) resource: wl_buffer::WlBuffer,
    pub(super) data: CommittedSurfaceBuffer,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) surface_size: Option<BufferSize>,
    pub(super) viewport_source: Option<ViewportSourceRect>,
    pub(super) viewport_destination: Option<BufferSize>,
    pub(super) buffer_scale: u32,
    pub(super) commit_sequence: SurfaceCommitSequence,
    pub(super) buffer_transform: wl_output::Transform,
    #[cfg(not(test))]
    pub(super) opaque_region: SurfaceOpaqueRegion,
}

#[derive(Debug, Clone)]
pub(in crate::compositor) enum CurrentSurfaceBuffer {
    Unmaterialized(PendingSurfaceBuffer),
    Materialized(MaterializedSurfaceBuffer),
}

impl CurrentSurfaceBuffer {
    pub(super) fn set_alpha_multiplier(&mut self, factor: u32) {
        match self {
            Self::Unmaterialized(buffer) => buffer.alpha_multiplier = factor,
            Self::Materialized(buffer) => buffer.alpha_multiplier = factor,
        }
    }

    pub(super) fn rgb_transfer(&self) -> crate::render_backend::buffer::SurfaceRgbTransfer {
        match self {
            Self::Unmaterialized(b) => b.rgb_transfer,
            Self::Materialized(b) => b.data.rgb_transfer(),
        }
    }

    pub(super) fn supports_rgb_transfer(&self, value: crate::render_backend::buffer::SurfaceRgbTransfer) -> bool {
        match self {
            Self::Unmaterialized(b) => b.data.supports_rgb_transfer(value),
            Self::Materialized(b) => b.data.supports_rgb_transfer(value),
        }
    }

    pub(super) fn set_rgb_transfer(&mut self, value: crate::render_backend::buffer::SurfaceRgbTransfer) {
        debug_assert!(self.supports_rgb_transfer(value));
        match self {
            Self::Unmaterialized(b) => b.rgb_transfer = value,
            Self::Materialized(b) => {
                let accepted = b.data.set_rgb_transfer(value);
                debug_assert!(accepted);
            }
        }
    }

    pub(super) fn color_conversion(&self) -> Option<crate::render_backend::yuv::Yuv420Conversion> {
        match self {
            Self::Unmaterialized(buffer) => buffer.color_conversion,
            Self::Materialized(buffer) => buffer.data.yuv_conversion(),
        }
    }

    pub(super) fn set_color_conversion(
        &mut self,
        conversion: Option<crate::render_backend::yuv::Yuv420Conversion>,
    ) {
        match self {
            Self::Unmaterialized(buffer) => buffer.color_conversion = conversion,
            Self::Materialized(buffer) => buffer.data.set_yuv_conversion(conversion),
        }
    }

    pub(super) fn buffer_id(&self) -> BufferId {
        match self {
            Self::Unmaterialized(buffer) => buffer.data.buffer_id(),
            Self::Materialized(buffer) => buffer.data.buffer_id(),
        }
    }

    pub(super) fn resource(&self) -> &wl_buffer::WlBuffer {
        match self {
            Self::Unmaterialized(buffer) => &buffer.resource,
            Self::Materialized(buffer) => &buffer.resource,
        }
    }

    pub(super) fn width(&self) -> io::Result<u32> {
        match self {
            Self::Unmaterialized(buffer) => buffer.data.width(),
            Self::Materialized(buffer) => Ok(buffer.data.size().width),
        }
    }

    pub(super) fn height(&self) -> io::Result<u32> {
        match self {
            Self::Unmaterialized(buffer) => buffer.data.height(),
            Self::Materialized(buffer) => Ok(buffer.data.size().height),
        }
    }

    pub(super) fn buffer_size(&self) -> Result<BufferSize, SurfaceMappingError> {
        BufferSize::new(
            self.width()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
            self.height()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
        )
        .ok_or(SurfaceMappingError::InvalidBufferSize)
    }

    pub(super) const fn is_shm(&self) -> bool {
        match self {
            Self::Unmaterialized(buffer) => buffer.data.is_shm(),
            Self::Materialized(buffer) => matches!(
                buffer.data.source(),
                crate::render_backend::buffer::SurfaceBufferSource::Shm
            ),
        }
    }

    pub(super) const fn is_dmabuf(&self) -> bool {
        !self.is_shm()
    }

    pub(super) fn x(&self) -> i32 {
        match self {
            Self::Unmaterialized(buffer) => buffer.x,
            Self::Materialized(buffer) => buffer.x,
        }
    }

    pub(super) fn y(&self) -> i32 {
        match self {
            Self::Unmaterialized(buffer) => buffer.y,
            Self::Materialized(buffer) => buffer.y,
        }
    }

    pub(super) fn commit_sequence(&self) -> SurfaceCommitSequence {
        match self {
            Self::Unmaterialized(buffer) => buffer.commit_sequence,
            Self::Materialized(buffer) => buffer.commit_sequence,
        }
    }

    pub(super) fn viewport_source(&self) -> Option<ViewportSourceRect> {
        match self {
            Self::Unmaterialized(buffer) => buffer.viewport_source,
            Self::Materialized(buffer) => buffer.viewport_source,
        }
    }

    pub(super) fn viewport_destination(&self) -> Option<BufferSize> {
        match self {
            Self::Unmaterialized(buffer) => buffer.viewport_destination,
            Self::Materialized(buffer) => buffer.viewport_destination,
        }
    }

    pub(super) fn buffer_transform(&self) -> wl_output::Transform {
        match self {
            Self::Unmaterialized(buffer) => buffer.buffer_transform,
            Self::Materialized(buffer) => buffer.buffer_transform,
        }
    }

    pub(super) fn content_mapping_for_state(
        &self,
        viewport: SurfaceViewportCommit,
        buffer_scale: u32,
        buffer_transform: wl_output::Transform,
        offset: Option<(i32, i32)>,
    ) -> Result<SurfaceContentMapping, SurfaceMappingError> {
        let buffer_size = BufferSize::new(
            self.width()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
            self.height()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
        )
        .ok_or(SurfaceMappingError::InvalidBufferSize)?;
        let surface_size = surface_size_for_state_with_buffer_size(
            buffer_size,
            viewport,
            buffer_scale,
            buffer_transform,
        )?;
        Ok(SurfaceContentMapping {
            x: offset.map_or_else(|| self.x(), |(x, _)| x),
            y: offset.map_or_else(|| self.y(), |(_, y)| y),
            surface_size,
            buffer_scale,
            buffer_transform,
            viewport_source: viewport.source,
            viewport_destination: viewport.destination,
        })
    }

    pub(super) fn current_content_mapping(
        &self,
    ) -> Result<SurfaceContentMapping, SurfaceMappingError> {
        self.content_mapping_for_state(
            SurfaceViewportCommit {
                source: self.viewport_source(),
                destination: self.viewport_destination(),
            },
            self.buffer_scale(),
            self.buffer_transform(),
            None,
        )
    }

    pub(super) fn update_content_mapping(
        &mut self,
        mapping: SurfaceContentMapping,
        commit_sequence: SurfaceCommitSequence,
    ) {
        match self {
            Self::Unmaterialized(buffer) => {
                buffer.x = mapping.x;
                buffer.y = mapping.y;
                buffer.surface_size = Some(mapping.surface_size);
                buffer.viewport_source = mapping.viewport_source;
                buffer.viewport_destination = mapping.viewport_destination;
                buffer.buffer_scale = mapping.buffer_scale;
                buffer.commit_sequence = commit_sequence;
                buffer.buffer_transform = mapping.buffer_transform;
            }
            Self::Materialized(buffer) => {
                buffer.x = mapping.x;
                buffer.y = mapping.y;
                buffer.surface_size = Some(mapping.surface_size);
                buffer.viewport_source = mapping.viewport_source;
                buffer.viewport_destination = mapping.viewport_destination;
                buffer.buffer_scale = mapping.buffer_scale;
                buffer.commit_sequence = commit_sequence;
                buffer.buffer_transform = mapping.buffer_transform;
            }
        }
    }

    fn buffer_scale(&self) -> u32 {
        match self {
            Self::Unmaterialized(buffer) => buffer.buffer_scale,
            Self::Materialized(buffer) => buffer.buffer_scale,
        }
    }
}

impl From<PendingSurfaceBuffer> for CurrentSurfaceBuffer {
    fn from(buffer: PendingSurfaceBuffer) -> Self {
        Self::Unmaterialized(buffer)
    }
}

#[derive(Debug, Clone)]
pub(super) struct SafeShmRelease(wl_buffer::WlBuffer);

impl SafeShmRelease {
    pub(super) fn into_buffer(self) -> wl_buffer::WlBuffer {
        self.0
    }
}

impl PendingSurfaceBuffer {
    pub(super) fn buffer_size(&self) -> Result<BufferSize, SurfaceMappingError> {
        BufferSize::new(
            self.data
                .width()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
            self.data
                .height()
                .map_err(|_| SurfaceMappingError::InvalidBufferSize)?,
        )
        .ok_or(SurfaceMappingError::InvalidBufferSize)
    }

    pub(super) fn content_mapping_for_state(
        &self,
        viewport: SurfaceViewportCommit,
        buffer_scale: u32,
        buffer_transform: wl_output::Transform,
    ) -> Result<SurfaceContentMapping, SurfaceMappingError> {
        let surface_size = self.surface_size_for_state(viewport, buffer_scale, buffer_transform)?;
        Ok(SurfaceContentMapping {
            x: self.x,
            y: self.y,
            surface_size,
            buffer_scale,
            buffer_transform,
            viewport_source: viewport.source,
            viewport_destination: viewport.destination,
        })
    }

    pub(super) fn apply_content_mapping(&mut self, mapping: SurfaceContentMapping) {
        self.viewport_source = mapping.viewport_source;
        self.viewport_destination = mapping.viewport_destination;
        self.buffer_scale = mapping.buffer_scale;
        self.buffer_transform = mapping.buffer_transform;
        self.surface_size = Some(mapping.surface_size);
    }

    pub(super) fn surface_size_for_state(
        &self,
        viewport: SurfaceViewportCommit,
        buffer_scale: u32,
        buffer_transform: wl_output::Transform,
    ) -> Result<BufferSize, SurfaceMappingError> {
        surface_size_for_state_with_buffer_size(
            self.buffer_size()?,
            viewport,
            buffer_scale,
            buffer_transform,
        )
    }

    pub(super) fn materialize_for_publication(
        &self,
        previous: Option<&CommittedSurfaceBuffer>,
        damage: &RenderableSurfaceDamage,
    ) -> io::Result<(MaterializedSurfaceBuffer, Option<SafeShmRelease>)> {
        let width = self.data.width()?;
        let height = self.data.height()?;
        let size = BufferSize::new(width, height).ok_or_else(invalid_shm_buffer)?;
        let (mut data, shm_release) = match &self.data {
            PendingBufferData::Shm(shm) => {
                let committed = materialize_shm_snapshot(shm, size, previous, damage)?;
                (committed, Some(SafeShmRelease(self.resource.clone())))
            }
            PendingBufferData::Dmabuf(data) => (
                CommittedSurfaceBuffer::dmabuf_handle(data.identity.clone(), data.handle.clone()),
                None,
            ),
        };
        data.set_yuv_conversion(self.color_conversion);
        if !data.set_rgb_transfer(self.rgb_transfer){
            return Err(io::Error::other("surface RGB description outside admitted buffer contract"));
        }
        Ok((
            MaterializedSurfaceBuffer {
                alpha_multiplier: self.alpha_multiplier,
                resource: self.resource.clone(),
                data,
                x: self.x,
                y: self.y,
                surface_size: self.surface_size,
                viewport_source: self.viewport_source,
                viewport_destination: self.viewport_destination,
                buffer_scale: self.buffer_scale,
                commit_sequence: self.commit_sequence,
                buffer_transform: self.buffer_transform,
                #[cfg(not(test))]
                opaque_region: self.opaque_region.clone(),
            },
            shm_release,
        ))
    }

    pub(super) fn release_target(&self) -> SurfaceBufferRelease {
        if let Some(point) = self.explicit_release.clone() {
            SurfaceBufferRelease::ExplicitSync(point)
        } else {
            SurfaceBufferRelease::WlBuffer(self.resource.clone())
        }
    }
}

impl MaterializedSurfaceBuffer {
    pub(super) fn buffer_id(&self) -> BufferId {
        self.data.buffer_id()
    }

    pub(super) fn to_renderable_surface(
        &self,
        surface_id: u32,
        placement: SurfacePlacement,
        generation: u64,
        damage: RenderableSurfaceDamage,
    ) -> RenderableSurface {
        let buffer_size = self.data.size();
        let surface_size = self.surface_size.unwrap_or(buffer_size);
        RenderableSurface {
            alpha_multiplier: self.alpha_multiplier,
            surface_id,
            x: self.x,
            y: self.y,
            width: surface_size.width,
            height: surface_size.height,
            placement,
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation,
            commit_sequence: self.commit_sequence,
            buffer: self.data.clone(),
            buffer_scale: self.buffer_scale,
            buffer_transform: self.buffer_transform,
            viewport_source: self.viewport_source,
            viewport_destination: self.viewport_destination,
            #[cfg(not(test))]
            opaque_region: self.opaque_region.clone(),
            damage,
        }
    }
}

fn surface_size_for_state_with_buffer_size(
    buffer_size: BufferSize,
    viewport: SurfaceViewportCommit,
    buffer_scale: u32,
    buffer_transform: wl_output::Transform,
) -> Result<BufferSize, SurfaceMappingError> {
    SurfaceBufferMapping::new(
        buffer_size,
        buffer_scale,
        buffer_transform,
        viewport.source.map(|source| {
            SurfaceGeometryRect::new(source.x, source.y, source.width, source.height)
        }),
        viewport.destination,
    )
    .map(SurfaceBufferMapping::surface_extent)
}

#[derive(Debug, Clone)]
pub(super) enum PendingBufferData {
    Shm(ShmBufferData),
    Dmabuf(DmabufBufferData),
}

impl PendingBufferData {
    pub(super) fn supports_rgb_transfer(&self, transfer: crate::render_backend::buffer::SurfaceRgbTransfer) -> bool {
        transfer.is_identity() || match self {
            Self::Shm(shm) => shm_drm_format(shm.format).supports_shm_rgb_transfer(),
            Self::Dmabuf(buffer) => buffer.handle.supports_opaque_rgb_transfer(),
        }
    }

    pub(super) const fn buffer_id(&self) -> BufferId {
        match self {
            Self::Shm(data) => data.identity.id(),
            Self::Dmabuf(data) => data.identity.id(),
        }
    }

    pub(super) const fn is_shm(&self) -> bool {
        matches!(self, Self::Shm(_))
    }

    pub(super) const fn is_dmabuf(&self) -> bool {
        matches!(self, Self::Dmabuf(_))
    }

    pub(super) fn dmabuf_handle(&self) -> Option<&DmabufBufferHandle> {
        match self {
            Self::Dmabuf(data) => Some(&data.handle),
            Self::Shm(_) => None,
        }
    }

    pub(super) fn width(&self) -> io::Result<u32> {
        match self {
            Self::Shm(data) => data.width(),
            Self::Dmabuf(data) => Ok(data.width()),
        }
    }

    pub(super) fn height(&self) -> io::Result<u32> {
        match self {
            Self::Shm(data) => data.height(),
            Self::Dmabuf(data) => Ok(data.height()),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum SurfaceBufferRelease {
    WlBuffer(wl_buffer::WlBuffer),
    ExplicitSync(ExplicitSyncPoint),
}

#[derive(Debug)]
pub(super) enum SurfaceBufferReleaseOutcome {
    Completed,
    Discarded,
    ExplicitSyncFailed(ExplicitSyncPoint),
}

#[derive(Debug, Clone)]
pub(super) struct DmabufReleaseObligation {
    pub(super) buffer_id: BufferId,
    pub(super) release: SurfaceBufferRelease,
}

impl DmabufReleaseObligation {
    pub(super) fn same_release_token(&self, other: &Self) -> bool {
        self.release.same_release_token(&other.release)
    }

    // An explicit point can be shared by distinct physical buffers. Keep
    // their proof obligations separate while retaining token-wide signaling.
    pub(super) fn same_release_use(&self, other: &Self) -> bool {
        self.same_release_token(other)
            && (!matches!(self.release, SurfaceBufferRelease::ExplicitSync(_))
                || self.buffer_id == other.buffer_id)
    }

    pub(super) fn explicit_token_key(&self) -> Option<(u64, u64)> {
        match &self.release {
            SurfaceBufferRelease::ExplicitSync(point) => {
                Some((point.timeline.import_identity(), point.point))
            }
            _ => None,
        }
    }
}

/// A coarse key for ordinary wl_buffers and an exact key for live syncobj
/// timelines. Protocol object ids are only client-local; the final comparison
/// must still use same_release_token, including its destroyed-resource rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ActiveReleaseBucket {
    WlBuffer(u32),
    ExplicitSync(u64, u64),
}

impl ActiveReleaseBucket {
    fn for_obligation(obligation: &DmabufReleaseObligation) -> Self {
        match &obligation.release {
            SurfaceBufferRelease::WlBuffer(buffer) => Self::WlBuffer(buffer.id().protocol_id()),
            SurfaceBufferRelease::ExplicitSync(point) => {
                Self::ExplicitSync(point.timeline.release_index_identity(), point.point)
            }
        }
    }
}

/// Own both indexes together, so even lifecycle rollback and shutdown cannot
/// bypass release-token tracking. Most buckets have one owner and allocate no
/// heap storage beyond the hash table itself.
#[derive(Debug, Default)]
pub(super) struct ActiveDmabufBuffers {
    by_surface: std::collections::HashMap<u32, DmabufReleaseObligation>,
    by_release: std::collections::HashMap<ActiveReleaseBucket, smallvec::SmallVec<[u32; 2]>>,
}

impl ActiveDmabufBuffers {
    pub(super) fn insert(
        &mut self,
        surface: u32,
        obligation: DmabufReleaseObligation,
    ) -> Option<DmabufReleaseObligation> {
        let key = ActiveReleaseBucket::for_obligation(&obligation);
        let old = self.by_surface.insert(surface, obligation);
        if let Some(previous) = &old {
            let old_key = ActiveReleaseBucket::for_obligation(previous);
            if old_key == key {
                return old;
            }
            self.remove_index(old_key, surface);
        }
        self.by_release.entry(key).or_default().push(surface);
        old
    }

    fn remove_index(&mut self, key: ActiveReleaseBucket, surface: u32) {
        let owners = self
            .by_release
            .get_mut(&key)
            .expect("active DMA-BUF release bucket missing");
        let position = owners
            .iter()
            .position(|owner| *owner == surface)
            .expect("active DMA-BUF release owner missing");
        owners.swap_remove(position);
        if owners.is_empty() {
            self.by_release.remove(&key);
        }
    }

    pub(super) fn remove(&mut self, surface: &u32) -> Option<DmabufReleaseObligation> {
        let old = self.by_surface.remove(surface)?;
        self.remove_index(ActiveReleaseBucket::for_obligation(&old), *surface);
        Some(old)
    }

    pub(super) fn get(&self, surface: &u32) -> Option<&DmabufReleaseObligation> {
        self.by_surface.get(surface)
    }

    pub(super) fn has_release(&self, obligation: &DmabufReleaseObligation) -> bool {
        self.has_other_release(obligation, None)
    }

    pub(super) fn has_release_use(&self, obligation: &DmabufReleaseObligation) -> bool {
        self.by_release
            .get(&ActiveReleaseBucket::for_obligation(obligation))
            .is_some_and(|owners| {
                owners.iter().any(|surface| {
                    self.by_surface
                        .get(surface)
                        .is_some_and(|active| active.same_release_use(obligation))
                })
            })
    }

    pub(super) fn has_other_release(
        &self,
        obligation: &DmabufReleaseObligation,
        excluded_surface: Option<u32>,
    ) -> bool {
        self.by_release
            .get(&ActiveReleaseBucket::for_obligation(obligation))
            .is_some_and(|owners| {
                owners.iter().any(|surface| {
                    Some(*surface) != excluded_surface
                        && self
                            .by_surface
                            .get(surface)
                            .is_some_and(|active| active.same_release_token(obligation))
                })
            })
    }

    pub(super) fn contains_key(&self, surface: &u32) -> bool {
        self.by_surface.contains_key(surface)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_surface.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.by_surface.is_empty()
    }
}

impl IntoIterator for ActiveDmabufBuffers {
    type Item = (u32, DmabufReleaseObligation);
    type IntoIter = std::collections::hash_map::IntoIter<u32, DmabufReleaseObligation>;

    fn into_iter(self) -> Self::IntoIter {
        self.by_surface.into_iter()
    }
}

#[cfg(test)]
#[test]
fn explicit_release_callbacks_distinguish_equal_points_on_different_imports() {
    let buffer = BufferId::for_tests(1);
    let first = SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(7, 5));
    let second = SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(7, 5));
    assert_ne!(
        BufferReleaseCallbackKey::for_release(buffer, &first),
        BufferReleaseCallbackKey::for_release(buffer, &second)
    );
    assert_eq!(
        BufferReleaseCallbackKey::for_release(buffer, &first),
        BufferReleaseCallbackKey::for_release(buffer, &first.clone())
    );
}

#[cfg(test)]
#[test]
fn active_dmabuf_index_tracks_shared_and_replaced_release_tokens() {
    let mut active = ActiveDmabufBuffers::default();
    let first = DmabufReleaseObligation {
        buffer_id: BufferId::for_tests(1),
        release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(7, 5)),
    };
    let distinct = DmabufReleaseObligation {
        buffer_id: first.buffer_id,
        release: SurfaceBufferRelease::ExplicitSync(ExplicitSyncPoint::for_tests(7, 5)),
    };
    let next = match &first.release {
        SurfaceBufferRelease::ExplicitSync(point) => {
            let mut point = point.clone();
            point.point += 1;
            DmabufReleaseObligation {
                buffer_id: first.buffer_id,
                release: SurfaceBufferRelease::ExplicitSync(point),
            }
        }
        _ => unreachable!(),
    };
    active.insert(1, first.clone());
    active.insert(2, first.clone());
    assert!(active.has_release(&first));
    assert!(active.has_other_release(&first, Some(1)));
    assert!(!active.has_release(&distinct));
    assert!(!active.has_release(&next));
    active.insert(1, next.clone());
    assert!(active.has_release(&next));
    assert!(!active.has_other_release(&first, Some(2)));
    active.remove(&2);
    assert!(!active.has_release(&first));
    active.insert(1, distinct.clone());
    assert!(!active.has_release(&next));
    assert!(active.has_release(&distinct));
    active.remove(&1);
    assert!(active.is_empty());
    assert!(active.by_release.is_empty());
}

impl SurfaceBufferRelease {
    /// Compares protocol completion identity, not the underlying client buffer allocation.
    /// An explicit-sync reuse of one `wl_buffer` has a new token when its timeline point changes.
    pub(super) fn same_release_token(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::WlBuffer(left), Self::WlBuffer(right)) => same_buffer_resource(left, right),
            (Self::ExplicitSync(left), Self::ExplicitSync(right)) => left == right,
            _ => false,
        }
    }

    pub(super) fn release(self) -> SurfaceBufferReleaseOutcome {
        match self {
            Self::WlBuffer(buffer) => {
                if !buffer.is_alive() || buffer.send_event(wl_buffer::Event::Release).is_err() {
                    SurfaceBufferReleaseOutcome::Discarded
                } else {
                    SurfaceBufferReleaseOutcome::Completed
                }
            }
            Self::ExplicitSync(point) => {
                if point.signal().is_ok() {
                    SurfaceBufferReleaseOutcome::Completed
                } else {
                    SurfaceBufferReleaseOutcome::ExplicitSyncFailed(point)
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct XdgSurfaceData {
    pub(super) surface: wl_surface::WlSurface,
    pub(super) reservation: XdgAssociationReservation,
}

#[derive(Debug)]
pub(super) struct SubsurfaceData {
    pub(super) surface: wl_surface::WlSurface,
    pub(super) parent: wl_surface::WlSurface,
}

#[derive(Debug)]
pub(super) struct XdgToplevelData {
    pub(super) surface: wl_surface::WlSurface,
}

#[derive(Debug)]
pub(super) struct XdgPopupData {
    pub(super) surface: wl_surface::WlSurface,
}

#[derive(Debug)]
pub(super) struct ViewportData {
    pub(super) surface: wl_surface::WlSurface,
}

impl From<wl_surface::WlSurface> for ViewportData {
    fn from(surface: wl_surface::WlSurface) -> Self {
        Self { surface }
    }
}

#[derive(Debug)]
pub(super) struct FractionalScaleData {
    pub(super) surface: wl_surface::WlSurface,
}

impl FractionalScaleData {
    pub(super) fn new(surface: wl_surface::WlSurface) -> Self {
        Self { surface }
    }

    pub(super) fn surface_id(&self) -> u32 {
        compositor_surface_id(&self.surface)
    }
}

pub(super) fn compositor_surface_id(surface: &wl_surface::WlSurface) -> u32 {
    surface
        .data::<SurfaceData>()
        .map(SurfaceData::surface_id)
        .filter(|surface_id| *surface_id != 0)
        .unwrap_or_else(|| surface.id().protocol_id())
}

impl From<wl_surface::WlSurface> for FractionalScaleData {
    fn from(surface: wl_surface::WlSurface) -> Self {
        Self::new(surface)
    }
}

#[cfg(test)]
mod surface_region_tests {
    use super::*;

    #[test]
    fn opaque_region_is_copied_and_double_buffered() {
        let surface = SurfaceData::new(1);
        let region = SurfaceInputRegion::Custom(vec![InputRegionOp::Add(
            InputRegionRect::new(2, 3, 10, 11).unwrap(),
        )]);
        surface.set_pending_opaque_region(region.clone());
        assert_eq!(surface.take_pending_opaque_region(), Some(region));
    }

    #[test]
    fn analytic_background_coverage_distinguishes_unchanged_clear_and_value() {
        let surface = SurfaceData::new(1);
        let coverage = EffectCoverage {
            blur_level: 0,
            liquid_glass: 0.0,
            glass_style: Default::default(),
            opacity: 1.0,
            rounded_rect: Some(crate::effects::EffectCoverageRoundedRect {
                x: 0.25,
                y: 0.5,
                width: 72.0,
                height: 34.0,
                radius: 17.0,
            }),
            triangle: None,
        };
        assert_eq!(surface.take_pending_background_effect_coverage(), None);
        surface.set_pending_background_effect_coverage(Some(coverage.clone()));
        assert_eq!(surface.committed_background_effect_coverage(), None);
        assert_eq!(
            surface.take_pending_background_effect_coverage(),
            Some(Some(coverage.clone()))
        );
        assert!(surface.apply_background_effect_coverage_change(Some(Some(coverage.clone()))));
        assert_eq!(
            surface.committed_background_effect_coverage(),
            Some(coverage)
        );

        surface.set_pending_background_effect_coverage(None);
        assert_eq!(
            surface.take_pending_background_effect_coverage(),
            Some(None)
        );
        assert!(surface.apply_background_effect_coverage_change(Some(None)));
        assert_eq!(surface.committed_background_effect_coverage(), None);
        assert!(!surface.apply_background_effect_coverage_change(None));
    }

    #[test]
    fn opaque_region_default_is_not_treated_as_full_surface() {
        let surface = SurfaceData::new(1);
        assert_eq!(
            surface.opaque_region_for_surface_size(10, 10),
            SurfaceOpaqueRegion::None
        );

        let full = SurfaceInputRegion::Custom(vec![InputRegionOp::Add(
            InputRegionRect::new(0, 0, 10, 10).expect("full opaque rect"),
        )]);
        assert!(surface.apply_opaque_region_change(Some(full)));
        assert_eq!(
            surface.opaque_region_for_surface_size(10, 10),
            SurfaceOpaqueRegion::Full
        );
    }

    #[test]
    fn opaque_region_subtract_preserves_a_conservative_hole() {
        let surface = SurfaceData::new(1);
        let region = SurfaceInputRegion::Custom(vec![
            InputRegionOp::Add(InputRegionRect::new(0, 0, 10, 10).unwrap()),
            InputRegionOp::Subtract(InputRegionRect::new(4, 4, 2, 2).unwrap()),
        ]);
        assert!(surface.apply_opaque_region_change(Some(region)));
        let opaque = surface.opaque_region_for_surface_size(10, 10);
        let SurfaceOpaqueRegion::Partial(rects) = opaque else {
            panic!("subtracted opaque region should remain partial");
        };
        assert_eq!(rects.len(), 4);
        assert!(rects.iter().all(|rect| rect.width > 0 && rect.height > 0));
    }

    #[test]
    fn null_input_region_resets_to_infinite_default() {
        let surface = SurfaceData::new(1);
        let region = SurfaceInputRegion::Custom(vec![InputRegionOp::Add(
            InputRegionRect::new(0, 0, 4, 4).unwrap(),
        )]);
        surface.set_pending_input_region(region);
        let pending = surface.take_pending_input_region();
        assert!(surface.apply_input_region_change(pending));
        assert!(surface.input_region_contains(1.0, 1.0, 10, 10));

        surface.set_pending_input_region(SurfaceInputRegion::Default);
        let pending = surface.take_pending_input_region();
        assert!(surface.apply_input_region_change(pending));
        assert!(surface.input_region_contains(9.0, 9.0, 10, 10));
    }

    #[test]
    fn region_destroy_after_set_does_not_change_pending_copy() {
        let region = RegionData::default();
        region.push(InputRegionOp::Add(
            InputRegionRect::new(0, 0, 4, 4).unwrap(),
        ));
        let snapshot = region.snapshot();
        region.push(InputRegionOp::Add(
            InputRegionRect::new(8, 8, 4, 4).unwrap(),
        ));
        assert_eq!(
            snapshot,
            SurfaceInputRegion::Custom(vec![InputRegionOp::Add(
                InputRegionRect::new(0, 0, 4, 4).unwrap(),
            )])
        );
    }
}

fn shm_drm_format(format: WEnum<wayland_server::protocol::wl_shm::Format>) -> DrmFormat {
    match format {
        WEnum::Value(wayland_server::protocol::wl_shm::Format::Argb8888) => DrmFormat::Argb8888,
        WEnum::Value(wayland_server::protocol::wl_shm::Format::Xrgb8888) => DrmFormat::Xrgb8888,
        WEnum::Value(_) => DrmFormat::Other(0),
        WEnum::Unknown(value) => DrmFormat::Other(value),
    }
}

/// Damage a commit writes into its snapshot, `None` when it is the whole buffer.
fn shm_pool_damage(
    damage: &RenderableSurfaceDamage,
    size: BufferSize,
) -> crate::render_backend::buffer::ShmPoolDamage {
    match damage {
        RenderableSurfaceDamage::Full | RenderableSurfaceDamage::HistoryLost => None,
        _ if damage.covers_surface(size.width, size.height) => None,
        _ => Some(damage.clipped_rects(size.width, size.height)),
    }
}

/// Snapshot a wl_shm commit. Snapshots of one surface share a pixel pool:
/// the vector of a retired snapshot comes back and is refreshed with only
/// the damage committed since it was written (the client buffer always holds
/// the full current content), instead of cloning the previous snapshot.
fn materialize_shm_snapshot(
    shm: &ShmBufferData,
    size: BufferSize,
    previous: Option<&CommittedSurfaceBuffer>,
    damage: &RenderableSurfaceDamage,
) -> io::Result<CommittedSurfaceBuffer> {
    use crate::render_backend::buffer::{ShmBufferSnapshot, ShmPixelPool, SurfaceBufferSource};

    let pixel_count = size.pixel_count().ok_or_else(invalid_shm_buffer)?;
    let previous_snapshot = previous
        .filter(|previous| previous.source() == SurfaceBufferSource::Shm)
        .and_then(CommittedSurfaceBuffer::shm_snapshot_ref);
    let same_buffer = previous.is_some_and(|previous| {
        previous.source() == SurfaceBufferSource::Shm
            && previous.buffer_id() == shm.identity.id()
            && previous.size() == size
    });
    let pool = previous_snapshot
        .and_then(ShmBufferSnapshot::pool)
        .unwrap_or_else(ShmPixelPool::shared);
    let current = if same_buffer {
        shm_pool_damage(damage, size)
    } else {
        None
    };
    let (reuse, sequence) = {
        let mut pool = pool
            .lock()
            .map_err(|_| io::Error::other("wl_shm pixel pool poisoned"))?;
        (pool.take_spare(pixel_count), pool.record(current.clone()))
    };

    let mut pixels;
    match (reuse, same_buffer) {
        (Some(reuse), true) => {
            pixels = reuse.pixels;
            match (reuse.stale, current) {
                (Some(mut rects), Some(current)) => {
                    rects.extend(current);
                    shm.read_pixels_into_with_damage(
                        &mut pixels,
                        &RenderableSurfaceDamage::from_rects(rects),
                    )?;
                }
                _ => shm.read_pixels_into(&mut pixels)?,
            }
        }
        (None, true) => {
            let previous_pixels = previous_snapshot.map(ShmBufferSnapshot::pixels);
            match (previous_pixels, current) {
                (Some(previous_pixels), Some(current)) => {
                    pixels = previous_pixels.to_vec();
                    shm.read_pixels_into_with_damage(
                        &mut pixels,
                        &RenderableSurfaceDamage::from_rects(current),
                    )?;
                }
                _ => {
                    pixels = Vec::new();
                    shm.read_pixels_into(&mut pixels)?;
                }
            }
        }
        (reuse, false) => {
            pixels = reuse.map(|reuse| reuse.pixels).unwrap_or_default();
            shm.read_pixels_into(&mut pixels)?;
        }
    }

    let snapshot = ShmBufferSnapshot::pooled(size, pixels, &pool, sequence)
        .map_err(|_| invalid_shm_buffer())?;
    Ok(CommittedSurfaceBuffer::pooled_shm_snapshot(
        shm.identity.clone(),
        snapshot,
        shm_drm_format(shm.format),
    ))
}
