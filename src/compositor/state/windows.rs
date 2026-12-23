use super::hit_testing::PointerSceneHit;
use super::pointer_constraints::PointerConstraintDeactivationReason;
use super::*;
use crate::compositor::decoration::types::ConfiguredXdgDecorationState;
use crate::compositor::window_state::{
    NormalRestoreGeometryObservation, NormalRestoreGeometrySource,
};
use crate::window_lifecycle_animation::{
    LifecycleDirection, LifecycleVisualGroup, ResolvedLifecycleTarget, canonical_visual_rect,
    presented_visual_rect,
};
use crate::wm::{
    LayoutMembership, SpecialWorkspaceToggleOutcome, WorkspaceLocation, WorkspaceSwitchOutcome,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PendingXwaylandRestoreWaitReason {
    NoAssociatedSurface,
    WrongSurfaceIdentity,
    NoCommittedContent,
    MissingAuthoritativeGeometry,
    MissingMaterializedGeometry,
    ParentRelativeCanonicalGeometry,
    ParentRelativeSource,
    GeometryMismatch,
    WrongGeneration,
}

impl PendingXwaylandRestoreWaitReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::NoAssociatedSurface => "no_associated_surface",
            Self::WrongSurfaceIdentity => "wrong_surface_identity",
            Self::NoCommittedContent => "no_committed_content",
            Self::MissingAuthoritativeGeometry => "missing_authoritative_geometry",
            Self::MissingMaterializedGeometry => "missing_materialized_geometry",
            Self::ParentRelativeCanonicalGeometry => "parent_relative_canonical_geometry",
            Self::ParentRelativeSource => "parent_relative_source",
            Self::GeometryMismatch => "geometry_mismatch",
            Self::WrongGeneration => "wrong_generation",
        }
    }
}

/// A pointer press that focused `window_id` but left its raise for the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) struct DeferredPressRaise {
    pub(in crate::compositor) window_id: WindowId,
    pub(in crate::compositor) button: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PendingXwaylandRestoreWait {
    reason: PendingXwaylandRestoreWaitReason,
    surface_id: Option<u32>,
    canonical_geometry: Option<WindowGeometry>,
    expected_rect: Option<PresentationRect>,
    committed_rect: Option<PresentationRect>,
    canonical_placement: Option<SurfacePlacement>,
    source_placement: Option<SurfacePlacement>,
    source_offset: Option<(i32, i32)>,
    logical_size: Option<(u32, u32)>,
    buffer_size: Option<crate::render_backend::buffer::BufferSize>,
}

impl PendingXwaylandRestoreWait {
    fn new(
        reason: PendingXwaylandRestoreWaitReason,
        surface_id: Option<u32>,
        canonical_geometry: Option<WindowGeometry>,
        expected_rect: Option<PresentationRect>,
        source: Option<&RenderableSurface>,
    ) -> Self {
        Self {
            reason,
            surface_id,
            canonical_geometry,
            expected_rect,
            committed_rect: source.and_then(pending_xwayland_restore_surface_rect),
            canonical_placement: canonical_geometry.map(|geometry| geometry.placement),
            source_placement: source.map(|source| source.placement),
            source_offset: source.map(|source| (source.x, source.y)),
            logical_size: source.map(|source| (source.width, source.height)),
            buffer_size: source.map(RenderableSurface::buffer_size),
        }
    }
}

fn pending_xwayland_restore_surface_rect(source: &RenderableSurface) -> Option<PresentationRect> {
    if source.placement.parent_surface_id.is_some()
        || source.placement.root_mode != RootPlacementMode::Absolute
    {
        return None;
    }
    PresentationRect::new(
        f64::from(source.placement.local_x.saturating_add(source.x)),
        f64::from(source.placement.local_y.saturating_add(source.y)),
        f64::from(source.width),
        f64::from(source.height),
    )
}

fn pending_xwayland_restore_canonical_rect(
    geometry: WindowGeometry,
    materialized_rect: Option<PresentationRect>,
) -> Result<PresentationRect, PendingXwaylandRestoreWaitReason> {
    if geometry.placement.parent_surface_id.is_some() {
        return Err(PendingXwaylandRestoreWaitReason::ParentRelativeCanonicalGeometry);
    }
    let Some(rect) = materialized_rect else {
        return Err(PendingXwaylandRestoreWaitReason::MissingMaterializedGeometry);
    };
    if rect.width() != f64::from(geometry.width) || rect.height() != f64::from(geometry.height) {
        return Err(PendingXwaylandRestoreWaitReason::MissingMaterializedGeometry);
    }
    Ok(rect)
}

pub(super) fn lifecycle_diagnostics_enabled() -> bool {
    matches!(
        std::env::var("ASTREA_LIFECYCLE_DIAGNOSTICS").as_deref(),
        Ok("1" | "true" | "on")
    )
}

fn lifecycle_rect_diagnostic_fields(prefix: &str, rect: Option<PresentationRect>) -> String {
    match rect {
        Some(rect) => format!(
            "{prefix}_x={:.1} {prefix}_y={:.1} {prefix}_width={:.1} {prefix}_height={:.1}",
            rect.x(),
            rect.y(),
            rect.width(),
            rect.height(),
        ),
        None => format!("{prefix}_x=none {prefix}_y=none {prefix}_width=none {prefix}_height=none"),
    }
}

fn lifecycle_placement_diagnostic_fields(
    prefix: &str,
    placement: Option<SurfacePlacement>,
) -> String {
    let Some(placement) = placement else {
        return format!(
            "{prefix}_parent_surface_id=unavailable {prefix}_root_mode=unavailable {prefix}_local_x=unavailable {prefix}_local_y=unavailable"
        );
    };
    let parent_surface_id = placement
        .parent_surface_id
        .map_or_else(|| "none".to_owned(), |surface_id| surface_id.to_string());
    let root_mode = match placement.root_mode {
        RootPlacementMode::CascadedWindow => "cascaded_window",
        RootPlacementMode::Absolute => "absolute",
    };
    format!(
        "{prefix}_parent_surface_id={parent_surface_id} {prefix}_root_mode={root_mode} {prefix}_local_x={} {prefix}_local_y={}",
        placement.local_x, placement.local_y,
    )
}

fn pending_xwayland_restore_wait_fingerprint(wait: PendingXwaylandRestoreWait) -> u64 {
    use std::hash::{Hash, Hasher};

    fn rect_bits(rect: Option<PresentationRect>) -> Option<(u64, u64, u64, u64)> {
        rect.map(|rect| {
            (
                rect.x().to_bits(),
                rect.y().to_bits(),
                rect.width().to_bits(),
                rect.height().to_bits(),
            )
        })
    }

    fn placement_key(placement: Option<SurfacePlacement>) -> Option<(Option<u32>, i32, i32, u8)> {
        placement.map(|placement| {
            (
                placement.parent_surface_id,
                placement.local_x,
                placement.local_y,
                match placement.root_mode {
                    RootPlacementMode::CascadedWindow => 0,
                    RootPlacementMode::Absolute => 1,
                },
            )
        })
    }

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    wait.reason.hash(&mut hasher);
    wait.surface_id.hash(&mut hasher);
    wait.canonical_geometry
        .map(|geometry| {
            (
                placement_key(Some(geometry.placement)),
                geometry.width,
                geometry.height,
            )
        })
        .hash(&mut hasher);
    rect_bits(wait.expected_rect).hash(&mut hasher);
    rect_bits(wait.committed_rect).hash(&mut hasher);
    placement_key(wait.canonical_placement).hash(&mut hasher);
    placement_key(wait.source_placement).hash(&mut hasher);
    wait.source_offset.hash(&mut hasher);
    wait.logical_size.hash(&mut hasher);
    wait.buffer_size
        .map(|size| (size.width, size.height))
        .hash(&mut hasher);
    hasher.finish()
}

fn record_pending_xwayland_restore_wait(
    last_fingerprint: &mut Option<u64>,
    suppressed_count: &mut u64,
    fingerprint: u64,
) -> Option<u64> {
    if *last_fingerprint == Some(fingerprint) {
        *suppressed_count = suppressed_count.saturating_add(1);
        return None;
    }
    *last_fingerprint = Some(fingerprint);
    Some(std::mem::take(suppressed_count))
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PendingXwaylandRestoreSource {
    window_id: WindowId,
    handle: crate::xwayland::X11WindowHandle,
    surface_id: u32,
    generation: crate::xwayland::XwaylandGeneration,
    canonical_geometry: WindowGeometry,
    canonical_client_rect: PresentationRect,
    committed_client_rect: PresentationRect,
    logical_width: u32,
    logical_height: u32,
    buffer_size: crate::render_backend::buffer::BufferSize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PendingXwaylandRestoreReadiness {
    Waiting(PendingXwaylandRestoreWait),
    Ready(PendingXwaylandRestoreSource),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum WindowModeRequestSource {
    XdgClient,
    CompositorShortcut,
    Decoration,
    ControlPlane,
    X11Ewmh,
    OtherInternal,
}

impl WindowModeRequestSource {
    fn label(self) -> &'static str {
        match self {
            Self::XdgClient => "xdg_client",
            Self::CompositorShortcut => "compositor_shortcut",
            Self::Decoration => "decoration",
            Self::ControlPlane => "control_plane",
            Self::X11Ewmh => "x11_ewmh",
            Self::OtherInternal => "other_internal",
        }
    }
}

impl CompositorState {
    pub(in crate::compositor) fn trace_window_mode_request(
        &self,
        root_surface_id: u32,
        requested_mode: ToplevelMode,
        source: WindowModeRequestSource,
        target_geometry: Option<WindowGeometry>,
    ) {
        if !super::runtime_files::compositor_debug_surface_logging_enabled() {
            return;
        }

        let window_id = self.window_id_for_surface(root_surface_id);
        let window = window_id.and_then(|window_id| self.window(window_id));
        let scene_node_id =
            window_id.and_then(|window_id| self.scene_node_id_for_window_group(window_id));
        let presented = self.presented_window_geometry(root_surface_id).is_some();
        let geometry_member = scene_node_id.and_then(|node| {
            self.presentation_animator.active_transaction_member(
                node,
                crate::presentation_animation::PresentationPropertyKind::Geometry,
            )
        });
        let opacity_member = scene_node_id.and_then(|node| {
            self.presentation_animator.active_transaction_member(
                node,
                crate::presentation_animation::PresentationPropertyKind::Opacity,
            )
        });
        let geometry_transaction = geometry_member.map(|member| member.transaction_id());
        let geometry_revision = geometry_member.map(|member| member.revision_id());
        let opacity_transaction = opacity_member.map(|member| member.transaction_id());
        let opacity_revision = opacity_member.map(|member| member.revision_id());
        let window_open_activity = self.window_open_presentation_activity(root_surface_id);
        let maximized_open_policy = self
            .animation_control
            .configuration()
            .animate_maximized_window_open;
        let mode_transition_policy = if requested_mode == ToplevelMode::Maximized
            && !maximized_open_policy
            && window_open_activity.is_active()
        {
            "window_open_instant_maximize"
        } else {
            "ordinary"
        };
        let previous_mode = window.map(|window| window.state.mode());
        let app_id = window
            .and_then(|window| window.metadata.app_id.as_deref())
            .unwrap_or("<unknown>");
        let title = window
            .and_then(|window| window.metadata.title.as_deref())
            .unwrap_or("<unknown>");

        eprintln!(
            "oblivion-one compositor: event=window_mode_request root_surface_id={root_surface_id} window_id={window_id:?} app_id={app_id:?} title={title:?} source={} previous_mode={previous_mode:?} requested_mode={requested_mode:?} presented={presented} window_open_active={} window_open_geometry_exact={} window_open_opacity_exact={} maximized_open_policy={maximized_open_policy} mode_transition_policy={mode_transition_policy} geometry_transaction={geometry_transaction:?} geometry_revision={geometry_revision:?} opacity_transaction={opacity_transaction:?} opacity_revision={opacity_revision:?} canonical_geometry={:?} visual_geometry={:?} target_geometry={target_geometry:?}",
            source.label(),
            window_open_activity.is_active(),
            window_open_activity.geometry_exact,
            window_open_activity.opacity_exact,
            self.current_root_window_geometry(root_surface_id),
            self.current_visual_root_window_geometry(root_surface_id),
        );
    }

    pub(in crate::compositor) fn x11_window_wants_initial_focus(
        &self,
        window_id: WindowId,
    ) -> bool {
        self.window(window_id)
            .is_some_and(DesktopWindow::is_normal_x11_role)
    }

    pub(in crate::compositor) fn focus_desktop_window(
        &mut self,
        window_id: WindowId,
        reason: WindowFocusReason,
    ) -> WindowFocusOutcome {
        // Hovering a revealed window's sliver must not bring the windows back;
        // a new window, a restore or a shell activation does, like macOS.
        if !matches!(reason, WindowFocusReason::PointerEnter) {
            self.restore_desktop_reveal(reason.label());
        }
        if matches!(reason, WindowFocusReason::InitialMap) && !self.map_focus_allowed() {
            return WindowFocusOutcome::Unavailable;
        }
        let window_id = self.modal_focus_target(window_id);
        let Some(window) = self.window(window_id) else {
            return WindowFocusOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed
            || window.state.is_minimized()
            || !window.is_normal_x11_role()
            || !self.window_is_visible_in_active_scene(window_id)
        {
            return WindowFocusOutcome::Unavailable;
        }
        if matches!(window.backend, WindowBackend::Xdg(_))
            && self
                .xdg_surface_lifecycle(window.root_surface_id)
                .is_some_and(|lifecycle| !lifecycle.currently_mapped)
        {
            return WindowFocusOutcome::Unavailable;
        }
        let surface_id = window.root_surface_id;
        let Some(surface) = self.surface_resource_by_id(surface_id) else {
            return WindowFocusOutcome::Unavailable;
        };
        let desktop_window_changed = self.focused_window_id != Some(window_id);
        self.set_desktop_focus(surface, reason.label());
        if desktop_window_changed {
            WindowFocusOutcome::Changed
        } else {
            WindowFocusOutcome::NoChange
        }
    }

    /// Initial map is a foreground activation, not just keyboard focus.
    /// Keep the map-focus guards and raise only after focus was accepted.
    pub(in crate::compositor) fn focus_and_raise_new_window(
        &mut self,
        window_id: WindowId,
        reason: WindowFocusReason,
    ) -> WindowFocusOutcome {
        let outcome = self.focus_desktop_window(window_id, reason);
        if outcome == WindowFocusOutcome::Unavailable {
            return outcome;
        }
        let target = self.modal_focus_target(window_id);
        if self.focused_window_id != Some(target) {
            return WindowFocusOutcome::Unavailable;
        }
        if self.raise_window_id(target) {
            self.restack_for_window_raise_change();
        }
        outcome
    }

    pub(in crate::compositor) fn map_focus_allowed(&self) -> bool {
        !self.window_interaction_active()
            && self.held_pointer_buttons.is_empty()
            && self.implicit_pointer_grab.is_none()
            && self.topmost_popup_grab_surface_id().is_none()
            && self.active_locked_pointer_binding().is_none()
            && self.active_confined_pointer_binding().is_none()
            && self.active_drag.is_none()
            && self.active_exclusive_layer_surface_id().is_none()
    }

    pub(in crate::compositor) fn activate_desktop_window(
        &mut self,
        window_id: WindowId,
        reason: WindowFocusReason,
    ) -> WindowActivationOutcome {
        self.activate_desktop_window_with(window_id, reason, false)
    }

    /// Like `activate_desktop_window`, but a window that is not yet on top keeps
    /// its stacking position: focus moves now, the raise (and the Slide Back
    /// that goes with it) waits for `resolve_deferred_press_raise`. Returns
    /// whether the raise was deferred.
    pub(in crate::compositor) fn activate_desktop_window_deferring_raise(
        &mut self,
        window_id: WindowId,
        button: u32,
    ) -> WindowActivationOutcome {
        let outcome =
            self.activate_desktop_window_with(window_id, WindowFocusReason::PointerPress, true);
        if outcome != WindowActivationOutcome::Unavailable {
            self.deferred_press_raise = Some(DeferredPressRaise { window_id, button });
        }
        outcome
    }

    /// Button release: raises the window whose press was deferred, unless the
    /// gesture became a drag-and-drop (a raise then would cover the drop target).
    pub(in crate::compositor) fn resolve_deferred_press_raise(&mut self, button: u32) {
        if self
            .deferred_press_raise
            .is_none_or(|deferred| deferred.button != button)
        {
            return;
        }
        let Some(deferred) = self.deferred_press_raise.take() else {
            return;
        };
        if self.wayland_pointer_dnd_routing_active() {
            return;
        }
        let _ = self.activate_desktop_window(deferred.window_id, WindowFocusReason::PointerPress);
    }

    /// An admitted move/resize is no longer a potential data drag. Consume
    /// the pending click raise for this window before the first motion, without
    /// starting Slide Back (which temporarily raises the covering windows).
    pub(in crate::compositor) fn resolve_deferred_interaction_raise(
        &mut self,
        window_id: WindowId,
    ) {
        if self
            .deferred_press_raise
            .is_none_or(|deferred| deferred.window_id != window_id)
        {
            return;
        }
        self.deferred_press_raise = None;
        let target = self.modal_focus_target(window_id);
        if self.focused_window_id != Some(target) {
            return;
        }
        let family = self.x11_subtree_order(target);
        if family.is_empty() || self.window_stacking.ends_with(&family) {
            return;
        }
        if let Some(root) = self.window(target).map(|window| window.root_surface_id) {
            let _ = self.raise_root_window(root);
        }
    }

    fn activate_desktop_window_with(
        &mut self,
        window_id: WindowId,
        reason: WindowFocusReason,
        defer_raise: bool,
    ) -> WindowActivationOutcome {
        self.restore_desktop_reveal("activate");
        let window_id = self.modal_focus_target(window_id);
        self.bring_minimized_window_to_active_workspace(window_id);
        let Some(target_location) = self
            .window(window_id)
            .and_then(|window| window.management.map(|management| management.location()))
        else {
            return WindowActivationOutcome::Unavailable;
        };
        match target_location {
            WorkspaceLocation::Regular(target_workspace) => {
                if target_workspace != self.active_workspace()
                    && matches!(
                        self.activate_workspace(target_workspace),
                        WorkspaceSwitchOutcome::UnknownWorkspace
                    )
                {
                    return WindowActivationOutcome::Unavailable;
                }
            }
            // Like Hyprland, activating a window of a hidden special workspace
            // shows that special (switching away from another visible one).
            WorkspaceLocation::Special(special) => {
                if self.workspace_manager.visible_special_workspace() != Some(special)
                    && matches!(
                        self.toggle_special_workspace(special),
                        SpecialWorkspaceToggleOutcome::UnknownSpecial { .. }
                    )
                {
                    return WindowActivationOutcome::Unavailable;
                }
            }
        }
        let Some(window) = self.window(window_id) else {
            return WindowActivationOutcome::Unavailable;
        };
        if window.kind != DesktopWindowKind::Managed || !window.is_normal_x11_role() {
            return WindowActivationOutcome::Unavailable;
        }
        let backend = window.backend;
        let was_minimized = window.state.is_minimized();
        let root_surface_id = window.root_surface_id;
        if matches!(backend, WindowBackend::Xdg(_))
            && self.surface_resource_by_id(root_surface_id).is_none()
        {
            return WindowActivationOutcome::Unavailable;
        }
        if was_minimized && !self.restore_minimized_desktop_window_contents(window_id, None) {
            return WindowActivationOutcome::Unavailable;
        }
        if was_minimized
            && self
                .window(window_id)
                .is_some_and(|window| window.state.is_minimized())
        {
            if let WindowBackend::X11(handle) = backend {
                self.pending_x11_activation = Some(PendingX11Activation { window_id, handle });
                return WindowActivationOutcome::Changed;
            }
            return WindowActivationOutcome::Unavailable;
        }
        let root_surface_id = self
            .window(window_id)
            .map(|window| window.root_surface_id)
            .unwrap_or(root_surface_id);
        if self.surface_resource_by_id(root_surface_id).is_none() {
            if let WindowBackend::X11(handle) = backend
                && was_minimized
            {
                self.pending_x11_activation = Some(PendingX11Activation { window_id, handle });
                return WindowActivationOutcome::Changed;
            }
            return WindowActivationOutcome::Unavailable;
        }
        let focus_outcome = self.focus_desktop_window(window_id, reason);
        if focus_outcome == WindowFocusOutcome::Unavailable {
            return WindowActivationOutcome::Unavailable;
        }
        let family = self.x11_subtree_order(window_id);
        let already_topmost = !family.is_empty() && self.window_stacking.ends_with(&family);
        let slide_back_reason = !matches!(
            reason,
            WindowFocusReason::InitialMap | WindowFocusReason::Restore
        );
        let stacking_before_raise = (!already_topmost && !was_minimized && slide_back_reason)
            .then(|| self.window_stacking.clone());
        let raised = !already_topmost
            && !(defer_raise && !was_minimized)
            && self.raise_root_window(root_surface_id);
        if raised && let Some(old_stacking) = stacking_before_raise {
            self.begin_window_slide_back(window_id, &old_stacking);
        }
        if !was_minimized && !raised && focus_outcome == WindowFocusOutcome::NoChange {
            WindowActivationOutcome::NoChange
        } else {
            WindowActivationOutcome::Changed
        }
    }

    pub(in crate::compositor) fn focus_desktop_window_at_pointer_target(
        &mut self,
        target: &PointerTarget,
    ) -> WindowFocusOutcome {
        self.focus_desktop_window_at_pointer_scene_hit(&PointerSceneHit::Client {
            target: target.clone(),
        })
    }

    pub(in crate::compositor) fn focus_desktop_window_for_pointer_motion_target(
        &mut self,
        target: &PointerTarget,
    ) {
        let target_root = self.root_surface_id_for_surface(compositor_surface_id(&target.surface));
        let target_window = self.window_id_for_surface(target_root);
        let already_focused_window = target_window.is_some_and(|window_id| {
            self.focused_window_id == Some(window_id)
                && self.focused_surface.as_ref().is_some_and(|surface| {
                    let root = self.root_surface_id_for_surface(compositor_surface_id(surface));
                    self.window_id_for_surface(root) == Some(window_id)
                })
        });
        if already_focused_window {
            if self.pointer_hit_instrumentation_enabled {
                self.pointer_hit_metrics.desktop_focus_fast_noops = self
                    .pointer_hit_metrics
                    .desktop_focus_fast_noops
                    .saturating_add(1);
            }
            return;
        }
        self.focus_desktop_window_at_pointer_target(target);
    }

    /// Focus follows the mouse only when the mouse moves, like Hyprland's
    /// `follow_mouse = 1`. A scene change under a resting pointer (a window
    /// mapping, a workspace switch, a decoration update) re-picks the pointer
    /// target but keeps keyboard focus, so a newly opened window is not
    /// replaced by the window the pointer happens to rest on. Only when no
    /// window holds focus (the focused one closed) does the window under the
    /// pointer take it.
    pub(in crate::compositor) fn focus_desktop_window_for_scene_refresh(
        &mut self,
        hit: &PointerSceneHit,
    ) -> WindowFocusOutcome {
        if self
            .focused_window_id
            .is_some_and(|window_id| self.window(window_id).is_some())
        {
            return WindowFocusOutcome::NoChange;
        }
        self.focus_desktop_window_at_pointer_scene_hit(hit)
    }

    pub(in crate::compositor) fn focus_desktop_window_at_pointer_scene_hit(
        &mut self,
        hit: &PointerSceneHit,
    ) -> WindowFocusOutcome {
        if self.pointer_hit_instrumentation_enabled {
            self.pointer_hit_metrics.desktop_focus_pipeline_invocations += 1;
        }
        if self.window_interaction_active()
            || !self.held_pointer_buttons.is_empty()
            || self.implicit_pointer_grab.is_some()
            || self.topmost_popup_grab_surface_id().is_some()
            || self.active_locked_pointer_binding().is_some()
            || self.active_confined_pointer_binding().is_some()
            || self.active_drag.is_some()
            || self.active_exclusive_layer_surface_id().is_some()
        {
            return WindowFocusOutcome::Unavailable;
        }
        let window_id = match hit {
            PointerSceneHit::Client { target } => {
                let root_surface_id =
                    self.root_surface_id_for_surface(compositor_surface_id(&target.surface));
                let Some(window_id) = self.window_id_for_surface(root_surface_id) else {
                    return WindowFocusOutcome::Unavailable;
                };
                window_id
            }
            PointerSceneHit::Decoration { window_id, .. } => *window_id,
            PointerSceneHit::None => return WindowFocusOutcome::Unavailable,
        };
        let focused_surface_window_id = self.focused_surface.as_ref().and_then(|surface| {
            let root_surface_id = self.root_surface_id_for_surface(compositor_surface_id(surface));
            self.window_id_for_surface(root_surface_id)
        });
        if self.focused_window_id == Some(window_id) && focused_surface_window_id == Some(window_id)
        {
            if self.pointer_hit_instrumentation_enabled {
                self.pointer_hit_metrics.desktop_focus_same_window_noops += 1;
            }
            return WindowFocusOutcome::NoChange;
        }
        if self.focused_window_in_mode_transition() {
            return WindowFocusOutcome::Unavailable;
        }
        // An app explicitly raised over fullscreen must not disappear merely
        // because the pointer crosses the exposed fullscreen background.
        // PointerPress and explicit activation still return focus to it.
        if !self.fullscreen_presentation_roots.is_empty()
            && let Some(root) = self.window(window_id).map(|window| window.root_surface_id)
            && self
                .fullscreen_owner_for_scene_root(root)
                .is_some_and(|owner| {
                    self.root_belongs_to_fullscreen_owner_family(owner, root)
                        && self.focused_application_over_fullscreen(owner).is_some()
                })
        {
            return WindowFocusOutcome::NoChange;
        }
        self.focus_desktop_window(window_id, WindowFocusReason::PointerEnter)
    }

    /// While the focused window animates into or out of maximize/fullscreen,
    /// its input region still belongs to the old size, so a pointer resting
    /// over it can briefly hit the window behind. Moving focus there would
    /// send the animating client a deactivating configure mid-transition;
    /// Chromium answers that by committing its pending size at once, before
    /// its renderer has relaid out, which shows an old-size page over gray.
    fn focused_window_in_mode_transition(&self) -> bool {
        let Some(focused_window_id) = self.focused_window_id else {
            return false;
        };
        // Bound to the geometry track, so a client that never answers the
        // configure cannot pin focus past the animation.
        self.mode_transition_raise_roots
            .iter()
            .any(|&root_surface_id| {
                self.window_id_for_surface(root_surface_id) == Some(focused_window_id)
                    && self.mode_transition_raise_active(root_surface_id)
            })
    }

    pub(in crate::compositor) fn x11_focus_request_allowed(&self, handle: X11WindowHandle) -> bool {
        let Some(target_id) = self.window_id_for_x11_handle(handle) else {
            return false;
        };
        let Some(target) = self.window(target_id) else {
            return false;
        };
        if !target.is_normal_x11_role() {
            return false;
        }
        self.focused_window_id.is_none_or(|focused| {
            focused == target_id || target.relationships.transient_for == Some(focused)
        })
    }

    pub(in crate::compositor) fn register_toplevel_surface(
        &mut self,
        surface: wl_surface::WlSurface,
        xdg_surface: xdg_surface::XdgSurface,
        toplevel: xdg_toplevel::XdgToplevel,
        pid: Option<u32>,
    ) {
        let surface_id = compositor_surface_id(&surface);
        if self.is_cursor_surface(surface_id) {
            pointer_debug_log(format!(
                "cursor surface role isolation surface={} rejected=xdg-toplevel",
                surface_id
            ));
            return;
        }
        self.clear_resize_state_for_surfaces(&[surface_id]);
        let Ok(window_id) = self.allocate_window_id() else {
            return;
        };
        let mut desktop_window = DesktopWindow::new_xdg(window_id, surface_id);
        desktop_window.metadata.pid = pid;
        desktop_window.x11_proxy_client =
            pid.is_some_and(crate::compositor::desktop_window::pid_is_x11_proxy);
        if self.insert_desktop_window(desktop_window).is_err() {
            return;
        }
        self.toplevel_surfaces.insert(
            surface_id,
            ToplevelSurface {
                window_id,
                xdg_surface,
                toplevel,
                pending_constraints: None,
                wm_capabilities_sent: false,
            },
        );
        self.sync_scene_surface_metadata(surface_id);
    }

    pub(in crate::compositor) fn register_popup_surface(
        &mut self,
        surface: wl_surface::WlSurface,
        parent: Option<wl_surface::WlSurface>,
        xdg_surface: xdg_surface::XdgSurface,
        popup: xdg_popup::XdgPopup,
        positioner: XdgPositionerState,
    ) {
        let surface_id = compositor_surface_id(&surface);
        if self.is_cursor_surface(surface_id) {
            pointer_debug_log(format!(
                "cursor surface role isolation surface={} rejected=xdg-popup",
                surface_id
            ));
            return;
        }
        self.clear_resize_state_for_surfaces(&[surface_id]);
        let parent_owner = parent
            .as_ref()
            .map(compositor_surface_id)
            .map(|parent_id| self.popup_owner_for_parent(parent_id))
            .unwrap_or(PopupOwner::Toplevel(surface_id));
        let owner_root_id = match parent_owner {
            PopupOwner::Popup(parent_id) => self
                .popup_nodes
                .get(&parent_id)
                .map(|node| node.owner_root_id)
                .unwrap_or(parent_id),
            PopupOwner::LayerSurface(parent_id) | PopupOwner::Toplevel(parent_id) => parent_id,
        };
        self.popup_surfaces.insert(
            surface_id,
            PopupSurface {
                parent_surface_id: parent.as_ref().map(compositor_surface_id),
                xdg_surface,
                popup,
                positioner,
            },
        );
        self.attach_popup_node(
            surface_id,
            PopupNode {
                owner_root_id,
                parent: parent_owner,
                children: Vec::new(),
                lifecycle: PopupLifecycle::Alive,
                mapped: false,
                configured: false,
                popup_done_sent: false,
                grab_generation: None,
            },
        );
        self.sync_scene_surface_metadata(surface_id);
        popup_debug_log(|| {
            format!(
                "popup_create popup={surface_id} owner_root={owner_root_id} parent={parent_owner:?}"
            )
        });
        self.note_xdg_popup_created();
    }

    pub(in crate::compositor) fn unregister_toplevel_surface(&mut self, surface_id: u32) {
        let window_id = self
            .toplevel_surfaces
            .get(&surface_id)
            .map(|toplevel| toplevel.window_id);
        if self.toplevel_surfaces.contains_key(&surface_id)
            || self
                .surface_role_lifecycle(surface_id)
                .live_instance
                .is_some_and(|role| role == LiveRoleInstance::XdgToplevel)
        {
            self.retire_unpublished_work_for_xdg_role(
                surface_id,
                AcquireWatchCancelReason::RoleDestroyed,
            );
        }
        // A client that disconnects tears its wl_surface down first; that
        // path prepares the exit before scrubbing the surface's role and
        // content, so reuse it instead of re-admitting a scrubbed surface.
        let prepared_window_exit = window_id.is_some()
            && (self.window_exit_payloads.has_prepared_root(surface_id)
                || (self.surface_role(surface_id) == SurfaceRole::XdgToplevel
                    && self.prepare_window_exit(surface_id)));
        let location = window_id
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| window.management)
            .map(|management| management.location());
        self.unmap_xdg_role_surfaces(surface_id);
        self.toplevel_surfaces.remove(&surface_id);
        self.xdg_dialogs.remove(&surface_id);
        let removed_window = window_id
            .and_then(|window_id| self.remove_desktop_window(window_id))
            .is_some();
        self.clear_fullscreen_presentation_owner(surface_id);
        self.deactivate_role_instance_if(surface_id, SurfaceRole::XdgToplevel);
        self.surface_topology.remove_placement(surface_id);
        self.xdg_configure_serials.remove(&surface_id);
        self.clear_resize_state_for_surfaces(&[surface_id]);
        if prepared_window_exit {
            if removed_window {
                let _ = self.activate_prepared_window_exit(surface_id);
            } else {
                self.discard_prepared_window_exit(surface_id);
            }
        } else if removed_window {
            self.resume_window_exit_after_canonical_teardown(surface_id);
        }
        if removed_window {
            self.leave_special_workspace_if_emptied(location);
        }
    }

    pub(in crate::compositor) fn apply_pending_toplevel_constraints(&mut self, surface_id: u32) {
        let Some((window_id, pending)) =
            self.toplevel_surfaces
                .get_mut(&surface_id)
                .and_then(|toplevel| {
                    toplevel
                        .pending_constraints
                        .take()
                        .map(|pending| (toplevel.window_id, pending))
                })
        else {
            return;
        };
        if let Some(window) = self.window_mut(window_id) {
            window.constraints = pending;
        }
        let _ = self.reconcile_tiled_constraints(window_id);
    }

    pub(in crate::compositor) fn set_toplevel_parent(
        &mut self,
        surface_id: u32,
        parent_surface_id: Option<u32>,
    ) -> Result<(), ()> {
        if parent_surface_id == Some(surface_id) {
            return Err(());
        }
        let mut current = parent_surface_id;
        while let Some(candidate) = current {
            if candidate == surface_id {
                return Err(());
            }
            current = self
                .window_id_for_surface(candidate)
                .and_then(|window_id| self.window(window_id))
                .and_then(|window| window.relationships.parent)
                .and_then(|window_id| self.window(window_id))
                .map(|window| window.root_surface_id);
        }
        let Some(window_id) = self
            .toplevel_surfaces
            .get(&surface_id)
            .map(|toplevel| toplevel.window_id)
        else {
            return Err(());
        };
        let parent = parent_surface_id
            .and_then(|parent_surface_id| self.window_id_for_surface(parent_surface_id));
        if let Some(window) = self.window_mut(window_id) {
            if window.relationships.parent != parent {
                window.relationships.parent = parent;
                self.mark_astrea_toplevel_dirty(window_id);
            }
        }
        self.reconcile_workspace_inheritance();
        Ok(())
    }

    pub(in crate::compositor) fn unregister_xdg_surface_role(&mut self, surface_id: u32) {
        let window_id = self.window_id_for_surface(surface_id);
        self.xdg_foreign_surface_gone(surface_id);
        self.destroy_popup_children_for_parent(surface_id);

        self.unregister_toplevel_surface(surface_id);
        self.unregister_popup_surface(surface_id);
        self.clear_xdg_window_geometry_state(surface_id);
        self.surface_topology.remove_placement(surface_id);
        self.clear_popup_grab_for_surface_ids(&[surface_id]);
        self.popup_grab_stack.retain(|id| *id != surface_id);
        self.recent_input_serials
            .retain(|input| compositor_surface_id(&input.surface) != surface_id);
        self.clear_resize_state_for_surfaces(&[surface_id]);
        self.xdg_surface_resources.remove(&surface_id);
        self.xdg_surface_wm_bases.remove(&surface_id);
        self.xdg_surface_lifecycles.remove(&surface_id);
        self.xdg_decoration_states.remove(&surface_id);
        self.xdg_decoration_resources.remove(&surface_id);
        if self
            .decoration_button_capture
            .is_some_and(|capture| capture.root_surface_id == surface_id)
        {
            self.decoration_button_capture = None;
        }
        if self
            .decoration_button_hover
            .is_some_and(|(hover_window_id, _)| Some(hover_window_id) == window_id)
        {
            self.decoration_button_hover = None;
        }
        self.pending_titlebar_move = self
            .pending_titlebar_move
            .filter(|begin| begin.root_surface_id != surface_id);
        if self
            .decoration_titlebar_click_capture
            .is_some_and(|(captured_window_id, _)| Some(captured_window_id) == window_id)
        {
            self.decoration_titlebar_click_capture = None;
        }
        if self
            .decoration_last_titlebar_click
            .is_some_and(|(clicked_window_id, _, _, _)| Some(clicked_window_id) == window_id)
        {
            self.decoration_last_titlebar_click = None;
        }
        self.destroy_xdg_association(surface_id);
    }

    pub(in crate::compositor) fn grab_popup_surface(
        &mut self,
        surface: &wl_surface::WlSurface,
        seat: &wl_seat::WlSeat,
        serial: u32,
    ) -> bool {
        let surface_id = compositor_surface_id(surface);
        if !self.popup_node_is_alive(surface_id)
            || !resource_belongs_to_surface_client(seat, surface)
            || !self.validate_popup_grab_serial(serial, surface)
        {
            self.dismiss_popup_surface(surface_id);
            return false;
        }

        let Some(owner_client) = surface.client().map(|client| client.id()) else {
            self.dismiss_popup_surface(surface_id);
            return false;
        };
        let Some(owner_root_id) = self
            .popup_nodes
            .get(&surface_id)
            .map(|node| node.owner_root_id)
        else {
            self.dismiss_popup_surface(surface_id);
            return false;
        };
        let tree_root_popup_id = self.popup_tree_root(surface_id);
        if let Some(active) = &self.popup_grab
            && (active.owner_client != owner_client || active.owner_root_id != owner_root_id)
        {
            self.dismiss_popup_surface(active.tree_root_popup_id);
        }
        self.next_popup_grab_generation = self.next_popup_grab_generation.saturating_add(1);
        let generation = self.next_popup_grab_generation;
        if let Some(node) = self.popup_nodes.get_mut(&surface_id) {
            node.grab_generation = Some(generation);
        }
        self.popup_grab = Some(PopupGrab {
            owner_client,
            owner_root_id,
            tree_root_popup_id,
            focused_popup_id: surface_id,
            serial,
            generation,
        });
        self.popup_grab_stack.retain(|id| *id != surface_id);
        self.popup_grab_stack.push(surface_id);
        self.focus_surface(surface.clone());
        popup_debug_log(|| {
            format!(
                "popup_grab popup={surface_id} owner_root={owner_root_id} generation={generation} serial={serial}"
            )
        });
        true
    }

    pub(in crate::compositor) fn unregister_popup_surface(&mut self, surface_id: u32) {
        if self.popup_surfaces.contains_key(&surface_id)
            || self
                .surface_role_lifecycle(surface_id)
                .live_instance
                .is_some_and(|role| role == LiveRoleInstance::XdgPopup)
        {
            self.retire_unpublished_work_for_xdg_role(
                surface_id,
                AcquireWatchCancelReason::RoleDestroyed,
            );
        }
        self.destroy_popup_role(surface_id);
    }

    pub(in crate::compositor) fn popup_destroy_is_topmost(&self, surface_id: u32) -> bool {
        self.popup_grab_stack.last().is_none_or(|topmost| {
            *topmost == surface_id || !self.popup_grab_stack.contains(&surface_id)
        })
    }

    fn destroy_popup_role(&mut self, surface_id: u32) {
        let had_live_role = self.popup_surfaces.contains_key(&surface_id)
            || self
                .surface_role_lifecycle(surface_id)
                .live_instance
                .is_some_and(|role| role == LiveRoleInstance::XdgPopup);
        let children = self
            .popup_nodes
            .get(&surface_id)
            .map(|node| node.children.clone())
            .unwrap_or_default();
        for child_surface_id in children {
            self.destroy_popup_role(child_surface_id);
        }
        if self.popup_surfaces.contains_key(&surface_id)
            || self
                .surface_role_lifecycle(surface_id)
                .live_instance
                .is_some_and(|role| role == LiveRoleInstance::XdgPopup)
        {
            self.retire_unpublished_work_for_xdg_role(
                surface_id,
                AcquireWatchCancelReason::RoleDestroyed,
            );
        }
        let parent_surface_id = self
            .popup_surfaces
            .get(&surface_id)
            .and_then(|popup| popup.parent_surface_id);
        self.unmap_xdg_role_surfaces(surface_id);
        if self
            .pointer_surface
            .as_ref()
            .is_some_and(|surface| compositor_surface_id(surface) == surface_id)
        {
            self.clear_pointer_focus();
        }
        self.clear_popup_grab_for_surface_ids(&[surface_id]);
        self.popup_grab_stack.retain(|id| *id != surface_id);
        self.recent_input_serials
            .retain(|input| compositor_surface_id(&input.surface) != surface_id);
        self.popup_surfaces.remove(&surface_id);
        self.deactivate_role_instance_if(surface_id, SurfaceRole::XdgPopup);
        self.detach_popup_node(surface_id, PopupLifecycle::Destroyed);
        self.refresh_active_scene_popup_view();
        self.refresh_active_scene_surface_order();
        self.surface_topology.remove_placement(surface_id);
        self.clear_xdg_window_geometry_state(surface_id);
        self.clear_resize_state_for_surfaces(&[surface_id]);
        if !had_live_role {
            self.note_popup_lifecycle_redundant_cleanup();
        }
        popup_debug_log(|| {
            format!(
                "popup_destroy_role popup={surface_id} outcome={} reason=role_destroyed",
                if had_live_role {
                    "first_effective_destruction"
                } else {
                    "redundant_noop_cleanup"
                }
            )
        });
        if self
            .focused_surface
            .as_ref()
            .is_some_and(|surface| compositor_surface_id(surface) == surface_id)
        {
            if let Some(parent_surface) =
                parent_surface_id.and_then(|parent_id| self.surface_resource_by_id(parent_id))
            {
                self.focus_surface(parent_surface);
            } else {
                self.focused_surface = None;
                self.focused_window_id = None;
                if self
                    .keyboard_surface
                    .as_ref()
                    .is_some_and(|surface| compositor_surface_id(surface) == surface_id)
                {
                    self.clear_keyboard_focus();
                }
                let _ = self.focus_topmost_renderable_toplevel();
            }
        }
    }

    pub(in crate::compositor) fn dismiss_popup_surface(&mut self, surface_id: u32) -> bool {
        let Some(node) = self.popup_nodes.get(&surface_id).cloned() else {
            return false;
        };
        if node.lifecycle == PopupLifecycle::Destroyed {
            return false;
        }
        let child_popup_ids = node.children.clone();
        for child_surface_id in child_popup_ids {
            self.dismiss_popup_surface(child_surface_id);
        }

        if let Some(popup_node) = self.popup_nodes.get_mut(&surface_id) {
            popup_node.lifecycle = PopupLifecycle::Inert;
            popup_node.mapped = false;
        }
        if !node.popup_done_sent {
            if let Some(popup_surface) = self.popup_surfaces.get(&surface_id) {
                let _ = popup_surface.popup.send_event(xdg_popup::Event::PopupDone);
            }
            if let Some(popup_node) = self.popup_nodes.get_mut(&surface_id) {
                popup_node.popup_done_sent = true;
            }
        }
        self.unmap_xdg_role_surfaces(surface_id);
        self.clear_popup_grab_for_surface_ids(&[surface_id]);
        popup_debug_log(|| {
            format!(
                "popup_dismiss popup={surface_id} owner_root={} mapped=false inert=true",
                node.owner_root_id
            )
        });
        true
    }

    pub(in crate::compositor) fn popup_grab_to_dismiss_for_pointer_target(
        &self,
        target: Option<&PointerTarget>,
    ) -> Option<u32> {
        let popup_surface_id = self.topmost_popup_grab_surface_id()?;
        // Owner-events grab: a press on any surface of the grabbing client
        // is delivered to it and the client decides (Qt closes a submenu when
        // its parent menu is clicked). Only a press elsewhere breaks the grab,
        // and that dismisses every popup of it, like KWin and wlroots.
        if target.is_some_and(|target| {
            self.surface_belongs_to_popup_grab_owner(&target.surface, popup_surface_id)
        }) {
            return None;
        }

        Some(
            self.popup_grab
                .as_ref()
                .map(|grab| grab.tree_root_popup_id)
                .filter(|tree_root| self.popup_node_is_alive(*tree_root))
                .unwrap_or_else(|| self.popup_tree_root(popup_surface_id)),
        )
    }

    /// Whether `surface` belongs to the client that owns the popup grab
    /// whose topmost popup is `popup_surface_id`.
    fn surface_belongs_to_popup_grab_owner(
        &self,
        surface: &wl_surface::WlSurface,
        popup_surface_id: u32,
    ) -> bool {
        let owner = self
            .popup_grab
            .as_ref()
            .map(|grab| grab.owner_client.clone())
            .or_else(|| {
                self.popup_surfaces
                    .get(&popup_surface_id)
                    .and_then(|popup| popup.popup.client())
                    .map(|client| client.id())
            });
        owner.is_some_and(|owner| surface.client().is_some_and(|client| client.id() == owner))
    }

    pub(in crate::compositor) fn pointer_target_allowed_by_popup_grab(
        &self,
        target: &PointerTarget,
    ) -> bool {
        let Some(popup_surface_id) = self.topmost_popup_grab_surface_id() else {
            return true;
        };
        // xdg_popup.grab is an owner-events grab: the grabbing client gets
        // pointer events on all of its surfaces as normal. Restricting them to
        // the topmost popup hid the pointer from the parent menu, so Qt never
        // closed a submenu when the pointer moved back out of it (KDE does).
        self.surface_belongs_to_popup_grab_owner(&target.surface, popup_surface_id)
    }

    pub(in crate::compositor) fn pointer_scene_hit_allowed_by_popup_grab(
        &self,
        hit: &PointerSceneHit,
    ) -> bool {
        match hit {
            PointerSceneHit::Client { target } => self.pointer_target_allowed_by_popup_grab(target),
            PointerSceneHit::Decoration { .. } | PointerSceneHit::None => {
                self.topmost_popup_grab_surface_id().is_none()
            }
        }
    }

    pub(in crate::compositor) fn topmost_popup_grab_surface_id(&self) -> Option<u32> {
        self.popup_grab
            .as_ref()
            .map(|grab| grab.focused_popup_id)
            .filter(|surface_id| self.popup_node_is_alive(*surface_id))
            .or_else(|| {
                self.popup_grab_stack
                    .iter()
                    .rev()
                    .copied()
                    .find(|surface_id| self.popup_node_is_alive(*surface_id))
            })
    }

    pub(in crate::compositor) fn surface_is_descendant_of(
        &self,
        surface_id: u32,
        ancestor_surface_id: u32,
    ) -> bool {
        self.surface_topology
            .is_descendant_of(surface_id, ancestor_surface_id)
    }

    fn popup_owner_for_parent(&self, parent_id: u32) -> PopupOwner {
        if self.popup_nodes.contains_key(&parent_id) {
            PopupOwner::Popup(parent_id)
        } else if self.layer_surfaces.contains_key(&parent_id) {
            PopupOwner::LayerSurface(parent_id)
        } else {
            PopupOwner::Toplevel(parent_id)
        }
    }

    pub(in crate::compositor) fn popup_node_is_alive(&self, surface_id: u32) -> bool {
        self.popup_nodes.get(&surface_id).is_some_and(|node| {
            node.lifecycle == PopupLifecycle::Alive && self.popup_surfaces.contains_key(&surface_id)
        })
    }

    fn popup_tree_root(&self, surface_id: u32) -> u32 {
        let mut current = surface_id;
        for _ in 0..self.popup_nodes.len().saturating_add(1) {
            let Some(node) = self.popup_nodes.get(&current) else {
                return current;
            };
            match node.parent {
                PopupOwner::Popup(parent_id) if parent_id != current => current = parent_id,
                _ => return current,
            }
        }
        surface_id
    }

    fn attach_popup_node(&mut self, surface_id: u32, node: PopupNode) {
        if let Some(old_node) = self.popup_nodes.get(&surface_id).cloned() {
            self.unlink_popup_from_parent(surface_id, old_node.parent);
        }
        if let PopupOwner::Popup(parent_id) = node.parent
            && self.popup_would_create_cycle(surface_id, parent_id)
        {
            popup_debug_log(|| {
                format!(
                    "popup_associate popup={surface_id} parent_popup={parent_id} rejected=cycle"
                )
            });
            return;
        }
        let parent = node.parent;
        self.popup_nodes.insert(surface_id, node);
        self.link_popup_to_parent(surface_id, parent);
        self.refresh_active_scene_popup_view();
    }

    pub(in crate::compositor) fn relink_popup_node(
        &mut self,
        surface_id: u32,
        parent: PopupOwner,
        owner_root_id: u32,
    ) {
        let Some(old_parent) = self.popup_nodes.get(&surface_id).map(|node| node.parent) else {
            return;
        };
        if let PopupOwner::Popup(parent_id) = parent
            && self.popup_would_create_cycle(surface_id, parent_id)
        {
            popup_debug_log(|| {
                format!(
                    "popup_associate popup={surface_id} parent_popup={parent_id} rejected=cycle"
                )
            });
            return;
        }
        self.unlink_popup_from_parent(surface_id, old_parent);
        if let Some(node) = self.popup_nodes.get_mut(&surface_id) {
            node.parent = parent;
            node.owner_root_id = owner_root_id;
        }
        self.link_popup_to_parent(surface_id, parent);
        self.refresh_active_scene_popup_view();
        popup_debug_log(|| {
            format!(
                "popup_associate popup={surface_id} owner_root={owner_root_id} parent={parent:?}"
            )
        });
    }

    fn link_popup_to_parent(&mut self, surface_id: u32, parent: PopupOwner) {
        if let PopupOwner::Popup(parent_id) = parent
            && let Some(parent_node) = self.popup_nodes.get_mut(&parent_id)
            && !parent_node.children.contains(&surface_id)
        {
            parent_node.children.push(surface_id);
        }
    }

    fn unlink_popup_from_parent(&mut self, surface_id: u32, parent: PopupOwner) {
        if let PopupOwner::Popup(parent_id) = parent
            && let Some(parent_node) = self.popup_nodes.get_mut(&parent_id)
        {
            parent_node
                .children
                .retain(|child_id| *child_id != surface_id);
        }
    }

    fn popup_would_create_cycle(&self, surface_id: u32, parent_id: u32) -> bool {
        let mut current = parent_id;
        for _ in 0..self.popup_nodes.len().saturating_add(1) {
            if current == surface_id {
                return true;
            }
            let Some(parent_node) = self.popup_nodes.get(&current) else {
                return false;
            };
            match parent_node.parent {
                PopupOwner::Popup(next_id) if next_id != current => current = next_id,
                _ => return false,
            }
        }
        true
    }

    fn detach_popup_node(&mut self, surface_id: u32, lifecycle: PopupLifecycle) {
        let Some(mut node) = self.popup_nodes.remove(&surface_id) else {
            return;
        };
        node.lifecycle = lifecycle;
        self.unlink_popup_from_parent(surface_id, node.parent);
        self.clear_popup_grab_for_surface_ids(&[surface_id]);
    }

    pub(in crate::compositor) fn dismiss_popup_children_for_parent(
        &mut self,
        parent_surface_id: u32,
    ) {
        let child_popup_ids = self
            .popup_nodes
            .iter()
            .filter_map(|(popup_surface_id, node)| {
                (node.parent.surface_id() == parent_surface_id).then_some(*popup_surface_id)
            })
            .collect::<Vec<_>>();
        for popup_surface_id in child_popup_ids {
            self.dismiss_popup_surface(popup_surface_id);
        }
    }

    fn destroy_popup_children_for_parent(&mut self, parent_surface_id: u32) {
        let child_popup_ids = self
            .popup_nodes
            .iter()
            .filter_map(|(popup_surface_id, node)| {
                (node.parent.surface_id() == parent_surface_id).then_some(*popup_surface_id)
            })
            .collect::<Vec<_>>();
        for popup_surface_id in child_popup_ids {
            self.destroy_popup_role(popup_surface_id);
        }
    }

    pub(in crate::compositor) fn clear_popup_grab_for_surface_ids(&mut self, surface_ids: &[u32]) {
        let active = self.popup_grab.as_ref().is_some_and(|grab| {
            surface_ids.contains(&grab.focused_popup_id)
                || surface_ids.contains(&grab.tree_root_popup_id)
                || surface_ids.contains(&grab.owner_root_id)
        });
        if active && let Some(grab) = self.popup_grab.take() {
            popup_debug_log(|| {
                format!(
                    "popup_grab_clear owner_root={} tree_root={} focused={} serial={} generation={}",
                    grab.owner_root_id,
                    grab.tree_root_popup_id,
                    grab.focused_popup_id,
                    grab.serial,
                    grab.generation
                )
            });
        }
        self.popup_grab_stack
            .retain(|surface_id| !surface_ids.contains(surface_id));
    }

    pub(in crate::compositor) fn configure_popup_surface(
        &mut self,
        surface_id: u32,
        positioner: XdgPositionerState,
        reposition_token: Option<u32>,
    ) -> bool {
        if !self.popup_node_is_alive(surface_id) {
            return false;
        }
        if let Some(popup_surface) = self.popup_surfaces.get_mut(&surface_id) {
            popup_surface.positioner = positioner;
        }
        let Some(popup_surface) = self.popup_surfaces.get(&surface_id).cloned() else {
            return false;
        };
        let geometry = positioner
            .constrained_geometry(self.popup_constraint_target(&popup_surface, positioner));
        let placement = self.store_popup_surface_placement(surface_id, &popup_surface, geometry);
        if let Some(token) = reposition_token {
            let _ = popup_surface
                .popup
                .send_event(xdg_popup::Event::Repositioned { token });
        }
        if let Err(error) = popup_surface.popup.send_event(xdg_popup::Event::Configure {
            x: geometry.x,
            y: geometry.y,
            width: geometry.width,
            height: geometry.height,
        }) && compositor_debug_surface_logging_enabled()
        {
            eprintln!("oblivion-one compositor: failed to send popup configure: {error:?}");
        }
        self.send_xdg_surface_configure(surface_id, &popup_surface.xdg_surface, None);
        if compositor_debug_surface_logging_enabled() {
            eprintln!(
                "oblivion-one compositor: popup surface {surface_id} configured xdg={}x{}+{},{} placement={},{} parent={:?}",
                geometry.width,
                geometry.height,
                geometry.x,
                geometry.y,
                placement.local_x,
                placement.local_y,
                placement.parent_surface_id
            );
        }
        if let Some(node) = self.popup_nodes.get_mut(&surface_id) {
            node.configured = true;
        }
        popup_debug_log(|| {
            format!(
                "popup_configure popup={surface_id} owner_root={} placement={},{} size={}x{}",
                self.popup_nodes
                    .get(&surface_id)
                    .map(|node| node.owner_root_id)
                    .unwrap_or(surface_id),
                placement.local_x,
                placement.local_y,
                geometry.width,
                geometry.height
            )
        });
        true
    }

    pub(in crate::compositor) fn rebase_popup_surface_placement_for_xdg_geometry_change(
        &mut self,
        surface_id: u32,
        parent_origin_delta: (i32, i32),
        own_origin_delta: (i32, i32),
    ) -> bool {
        if parent_origin_delta == (0, 0) && own_origin_delta == (0, 0) {
            return false;
        }
        // A configured popup that has no buffer yet is rebased too: its first
        // buffer maps at the stored placement, so skipping it here would put
        // the popup where the parent's old geometry origin was (a GTK menu
        // jumped once it redrew under the pointer).
        if !self.popup_node_is_alive(surface_id) {
            return false;
        }
        let previous_placement = self.surface_placement(surface_id);
        let mut placement = previous_placement;
        placement.local_x = placement
            .local_x
            .saturating_add(parent_origin_delta.0)
            .saturating_sub(own_origin_delta.0);
        placement.local_y = placement
            .local_y
            .saturating_add(parent_origin_delta.1)
            .saturating_sub(own_origin_delta.1);
        if placement == previous_placement {
            return false;
        }

        self.store_surface_placement(surface_id, placement);
        if let Some(surface) = self
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == surface_id)
        {
            surface.placement = placement;
            // The scene caches the popup under its owning toplevel's tree, so
            // the geometry publisher's refresh of the popup's own xdg root
            // never reaches it: without this the popup is drawn and hit at
            // the pre-rebase spot until its next commit (GTK menus jumped by
            // their shadow margin when the pointer entered them).
            self.refresh_active_scene_surface(surface_id);
            self.advance_pointer_hit_generation();
        }
        if compositor_debug_surface_logging_enabled() {
            let reactive = self
                .popup_surfaces
                .get(&surface_id)
                .is_some_and(|popup| popup.positioner.reactive);
            eprintln!(
                "oblivion-one compositor: event=popup_geometry_rebase popup={surface_id} parent_origin_delta={parent_origin_delta:?} own_origin_delta={own_origin_delta:?} placement_before=({}, {}) placement_after=({}, {}) reactive={reactive} configure_sent=false",
                previous_placement.local_x,
                previous_placement.local_y,
                placement.local_x,
                placement.local_y,
            );
        }
        true
    }

    fn store_popup_surface_placement(
        &mut self,
        surface_id: u32,
        popup_surface: &PopupSurface,
        geometry: PopupRect,
    ) -> SurfacePlacement {
        let parent_window_geometry = popup_surface
            .parent_surface_id
            .and_then(|parent_id| self.effective_xdg_window_geometry(parent_id))
            .map(|geometry| geometry.geometry);
        let popup_window_geometry = self
            .effective_xdg_window_geometry(surface_id)
            .map(|geometry| geometry.geometry);
        let local_x = parent_window_geometry
            .map(|geometry| geometry.x)
            .unwrap_or_default()
            .saturating_add(geometry.x)
            .saturating_sub(
                popup_window_geometry
                    .map(|geometry| geometry.x)
                    .unwrap_or_default(),
            );
        let local_y = parent_window_geometry
            .map(|geometry| geometry.y)
            .unwrap_or_default()
            .saturating_add(geometry.y)
            .saturating_sub(
                popup_window_geometry
                    .map(|geometry| geometry.y)
                    .unwrap_or_default(),
            );
        let placement = popup_surface
            .parent_surface_id
            .map(|parent_surface_id| {
                SurfacePlacement::subsurface(parent_surface_id, local_x, local_y)
            })
            .unwrap_or_else(|| SurfacePlacement::root_at(local_x, local_y));
        self.store_surface_placement(surface_id, placement);
        placement
    }

    pub(in crate::compositor) fn configure_xdg_surface_if_needed(
        &mut self,
        surface_id: u32,
    ) -> bool {
        let Some(lifecycle) = self.xdg_surface_lifecycle(surface_id) else {
            return false;
        };
        if !lifecycle.needs_configure() || lifecycle.has_outstanding_configure() {
            return false;
        }

        if let Some(toplevel) = self.toplevel_surfaces.get(&surface_id).cloned() {
            return self
                .send_toplevel_configure(surface_id, &toplevel, 0, 0, &[], true)
                .is_some();
        }

        let Some(positioner) = self
            .popup_surfaces
            .get(&surface_id)
            .map(|popup| popup.positioner)
        else {
            return false;
        };
        if self.configure_popup_surface(surface_id, positioner, None) {
            return true;
        }

        false
    }

    pub(in crate::compositor) fn configure_xdg_surface_for_decoration(
        &mut self,
        surface_id: u32,
    ) -> bool {
        let can_schedule = self
            .xdg_surface_lifecycle(surface_id)
            .is_some_and(XdgSurfaceLifecycle::can_schedule_decoration_configure);
        let Some(toplevel) = self.toplevel_surfaces.get(&surface_id).cloned() else {
            return false;
        };
        let mode = self
            .toplevel_window_state(surface_id)
            .map(WindowState::mode)
            .unwrap_or(ToplevelMode::Normal);
        if mode == ToplevelMode::Normal {
            return can_schedule
                && self
                    .send_toplevel_configure(surface_id, &toplevel, 0, 0, &[], true)
                    .is_some();
        }

        // A stateful window keeps its states, and a maximized one's size depends on
        // whether it draws a titlebar. Chromium sends set_maximized before set_mode,
        // so that size may already be on its way to a client that has yet to commit.
        let geometry = self.window_geometry_for_surface_mode(surface_id, mode);
        let size_is_stale = self
            .xdg_configure_serials
            .get(&surface_id)
            .and_then(|serials| serials.latest_size)
            .is_some_and(|size| size != (geometry.width, geometry.height));
        if !can_schedule && !size_is_stale {
            return false;
        }
        let configured = self
            .send_configure_root_window_to(
                surface_id,
                ToplevelConfigureSize::Suggested {
                    width: geometry.width,
                    height: geometry.height,
                },
                mode.xdg_states(),
            )
            .is_some();
        if size_is_stale {
            self.set_surface_placement_with_cause(
                surface_id,
                geometry.placement,
                RenderGenerationCause::WindowDecoration,
            );
            self.install_toplevel_visual_geometry(surface_id, geometry);
        }
        configured
    }

    pub(in crate::compositor) fn send_toplevel_configure(
        &mut self,
        surface_id: u32,
        toplevel: &ToplevelSurface,
        width: u32,
        height: u32,
        states: &[xdg_toplevel::State],
        force_decoration_event: bool,
    ) -> Option<u32> {
        let decoration_mode = self.xdg_decoration_mode_for_configure(surface_id);
        if let Some(mode) = decoration_mode
            && self.xdg_decoration_configure_event_needed(surface_id, mode, force_decoration_event)
        {
            self.send_xdg_decoration_configure(surface_id, mode);
        }

        self.send_wm_capabilities_if_needed(surface_id);
        let activated = self.window_looks_active(toplevel.window_id);
        let mut latest_states = [None; 3];
        let mut sent_states = Vec::with_capacity(states.len() + 1);
        for state in states
            .iter()
            .copied()
            .filter(|state| *state != xdg_toplevel::State::Activated)
        {
            if let Some(slot) = latest_states.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(state);
            }
            sent_states.push(state);
        }
        if activated {
            sent_states.push(xdg_toplevel::State::Activated);
        }
        let suspended = toplevel.toplevel.version() >= 6
            && self
                .xdg_surface_lifecycle(surface_id)
                .is_some_and(|lifecycle| lifecycle.currently_mapped)
            && !self.surface_is_visible_for_frame_work(surface_id);
        if suspended {
            sent_states.push(xdg_toplevel::State::Suspended);
        }
        // Hyprland sends all four tiled states to every toplevel (xdg-shell v2+),
        // floating or not. Clients such as GTK and Firefox then drop their own
        // rounded corners, border and shadow and leave the frame to the compositor.
        // Tiled states are not recorded in `latest_states`: re-sends pass through
        // this function again and append them again.
        if toplevel.toplevel.version() >= 2 {
            sent_states.extend_from_slice(&[
                xdg_toplevel::State::TiledLeft,
                xdg_toplevel::State::TiledRight,
                xdg_toplevel::State::TiledTop,
                xdg_toplevel::State::TiledBottom,
            ]);
        }
        // xdg-shell v7: a maximized or fullscreen window fills its area and
        // cannot be resized from any edge, so every edge is constrained.
        // Clients stop drawing resize affordances there.
        if toplevel.toplevel.version() >= 7
            && states.iter().any(|state| {
                matches!(
                    state,
                    xdg_toplevel::State::Maximized | xdg_toplevel::State::Fullscreen
                )
            })
        {
            sent_states.extend_from_slice(&[
                xdg_toplevel::State::ConstrainedLeft,
                xdg_toplevel::State::ConstrainedRight,
                xdg_toplevel::State::ConstrainedTop,
                xdg_toplevel::State::ConstrainedBottom,
            ]);
        }
        if let Err(error) = toplevel
            .toplevel
            .send_event(xdg_toplevel::Event::Configure {
                width: width as i32,
                height: height as i32,
                states: xdg_toplevel_state_bytes(&sent_states),
            })
            && compositor_debug_surface_logging_enabled()
        {
            eprintln!("oblivion-one compositor: failed to send toplevel configure: {error:?}");
        }

        let serial =
            self.send_xdg_surface_configure(surface_id, &toplevel.xdg_surface, decoration_mode);
        let serial_state = self.xdg_configure_serials.entry(surface_id).or_default();
        serial_state.latest_size = Some((width, height));
        serial_state.latest_states = latest_states;
        serial_state.latest_activated = activated;
        serial_state.latest_suspended = suspended;
        Some(serial)
    }

    /// Resends the last toplevel configure to every mapped XDG toplevel whose
    /// activated state no longer matches keyboard focus. Chromium/Electron
    /// keep treating a window as minimized until a configure carries
    /// `activated`, so restore and focus changes must reach the client.
    ///
    /// Runs at the client flush boundary rather than inside request
    /// handling: an unmap commit drops focus before the xdg lifecycle
    /// resets, and a configure sent in between would be acked after the
    /// reset as an unknown serial.
    pub(in crate::compositor) fn sync_xdg_toplevel_activation(&mut self) {
        self.sync_frame_occlusion();
        if !std::mem::take(&mut self.xdg_activation_sync_pending) {
            return;
        }
        let stale = self
            .toplevel_surfaces
            .iter()
            .filter_map(|(surface_id, toplevel)| {
                if !toplevel.toplevel.is_alive()
                    || !self
                        .xdg_surface_lifecycle(*surface_id)
                        .is_some_and(|lifecycle| lifecycle.currently_mapped)
                {
                    return None;
                }
                let serial_state = self.xdg_configure_serials.get(surface_id)?;
                let size = serial_state.latest_size?;
                let activated = self.window_looks_active(toplevel.window_id);
                let suspended = toplevel.toplevel.version() >= 6
                    && !self.surface_is_visible_for_frame_work(*surface_id);
                (activated != serial_state.latest_activated
                    || suspended != serial_state.latest_suspended)
                    .then_some((
                        *surface_id,
                        toplevel.clone(),
                        size,
                        serial_state.latest_states,
                    ))
            })
            .collect::<Vec<_>>();
        for (surface_id, toplevel, (width, height), latest_states) in stale {
            let states = latest_states.into_iter().flatten().collect::<Vec<_>>();
            let _ =
                self.send_toplevel_configure(surface_id, &toplevel, width, height, &states, false);
        }
    }

    fn send_xdg_surface_configure(
        &mut self,
        surface_id: u32,
        xdg_surface: &xdg_surface::XdgSurface,
        decoration_mode: Option<ConfiguredXdgDecorationState>,
    ) -> u32 {
        let serial = self.next_configure_serial();
        if let Err(error) = xdg_surface.send_event(xdg_surface::Event::Configure { serial })
            && compositor_debug_surface_logging_enabled()
        {
            eprintln!(
                "oblivion-one compositor: failed to send xdg_surface configure serial={serial}: {error:?}"
            );
        }
        self.xdg_configure_serials
            .entry(surface_id)
            .or_default()
            .latest_sent = serial;
        self.record_xdg_configure_with_decoration(surface_id, serial, decoration_mode);
        if compositor_debug_surface_logging_enabled()
            && let Some(decoration) = decoration_mode
        {
            eprintln!(
                "oblivion-one compositor: event=xdg_decoration_configure_serial surface={surface_id} generation={} serial={serial} mode={:?}",
                decoration.generation.0, decoration.mode,
            );
        }
        debug_assert!(
            self.xdg_surface_lifecycle(surface_id)
                .is_some_and(|lifecycle| {
                    lifecycle
                        .configures
                        .iter()
                        .any(|configure| configure.serial == serial)
                }),
            "every emitted xdg_surface.configure must have a lifecycle record"
        );
        serial
    }

    pub(in crate::compositor) fn send_wm_capabilities_if_needed(&mut self, surface_id: u32) {
        let Some(toplevel) = self.toplevel_surfaces.get_mut(&surface_id) else {
            return;
        };
        if toplevel.toplevel.version() < 5 || toplevel.wm_capabilities_sent {
            return;
        }

        let mut capabilities = Vec::with_capacity(3 * std::mem::size_of::<u32>());
        for capability in [
            xdg_toplevel::WmCapabilities::Maximize,
            xdg_toplevel::WmCapabilities::Fullscreen,
            xdg_toplevel::WmCapabilities::Minimize,
        ] {
            capabilities.extend_from_slice(&(capability as u32).to_ne_bytes());
        }
        let _ = toplevel
            .toplevel
            .send_event(xdg_toplevel::Event::WmCapabilities { capabilities });
        toplevel.wm_capabilities_sent = true;
    }

    pub(in crate::compositor) fn popup_constraint_target(
        &self,
        popup_surface: &PopupSurface,
        positioner: XdgPositionerState,
    ) -> PopupRect {
        // xdg_positioner constrains the popup to the output (KWin, wlroots):
        // the output rectangle, expressed relative to the parent's window
        // geometry origin. Constraining to the parent window instead flipped
        // context menus opened near a window edge (Prism menus opened above
        // the pointer instead of below-right of it).
        if let Some(target) = self.popup_output_constraint_target(popup_surface, positioner) {
            return target;
        }

        if let Some((width, height)) = positioner.parent_size {
            return PopupRect::new(0, 0, width, height);
        }

        if let Some(surface_id) = popup_surface.parent_surface_id
            && let Some(geometry) = self.effective_xdg_window_geometry(surface_id)
        {
            return PopupRect::new(0, 0, geometry.geometry.width, geometry.geometry.height);
        }

        PopupRect::new(
            0,
            0,
            self.output_size.width as i32,
            self.output_size.height as i32,
        )
    }

    /// Output rectangle around the popup's anchor point, relative to the
    /// parent's window geometry origin. `None` while the parent has no
    /// position in the active scene.
    fn popup_output_constraint_target(
        &self,
        popup_surface: &PopupSurface,
        positioner: XdgPositionerState,
    ) -> Option<PopupRect> {
        let parent_surface_id = popup_surface.parent_surface_id?;
        let index = self
            .active_scene_surfaces()
            .iter()
            .position(|surface| surface.surface_id == parent_surface_id)?;
        let (surface_x, surface_y) = *self.active_scene_surface_origins().get(index)?;
        let (geometry_x, geometry_y) = self
            .effective_xdg_window_geometry(parent_surface_id)
            .map(|geometry| (geometry.geometry.x, geometry.geometry.y))
            .unwrap_or_default();
        let origin_x = surface_x.saturating_add(geometry_x);
        let origin_y = surface_y.saturating_add(geometry_y);
        let anchor = positioner.anchor_rect;
        let (out_x, out_y, width, height) = self.output_layout_rect_containing(
            origin_x
                .saturating_add(anchor.x)
                .saturating_add(anchor.width / 2),
            origin_y
                .saturating_add(anchor.y)
                .saturating_add(anchor.height / 2),
        );
        Some(PopupRect::new(
            out_x.saturating_sub(origin_x),
            out_y.saturating_sub(origin_y),
            width,
            height,
        ))
    }

    pub(in crate::compositor) fn resize_focused_window_to(
        &mut self,
        width: u32,
        height: u32,
    ) -> bool {
        let Some(surface_id) = self.focused_surface.as_ref().map(compositor_surface_id) else {
            return false;
        };
        let root_surface_id = self.root_surface_id_for_surface(surface_id);
        self.resize_root_window_to(root_surface_id, width, height)
    }

    pub(in crate::compositor) fn minimize_focused_window(&mut self) -> bool {
        let Some(surface_id) = self.focused_root_surface_id() else {
            return false;
        };
        self.minimize_root_window(surface_id)
    }

    pub(in crate::compositor) fn close_focused_window(&mut self) -> bool {
        let Some(window_id) = self.focused_window_id else {
            return false;
        };
        matches!(
            self.close_desktop_window_outcome(window_id),
            WindowActionOutcome::Changed
        )
    }

    pub(in crate::compositor) fn restore_next_minimized_window(&mut self) -> bool {
        let Some(window_id) = self.window_stacking.iter().copied().find(|window_id| {
            self.window(*window_id)
                .is_some_and(|window| window.state.is_minimized() && window.is_normal_x11_role())
        }) else {
            return false;
        };
        self.restore_minimized_desktop_window(window_id)
    }

    pub(in crate::compositor) fn activate_root_window(&mut self, surface_id: u32) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        !matches!(
            self.activate_desktop_window(window_id, WindowFocusReason::ShellActivation),
            WindowActivationOutcome::Unavailable
        )
    }

    pub(in crate::compositor) fn toggle_maximize_focused_window(&mut self) -> bool {
        let Some(surface_id) = self.focused_root_surface_id() else {
            return false;
        };
        self.toggle_root_window_mode(
            surface_id,
            ToplevelMode::Maximized,
            WindowModeRequestSource::ControlPlane,
        )
    }

    pub(in crate::compositor) fn toggle_maximize_desktop_window(
        &mut self,
        window_id: WindowId,
    ) -> bool {
        let Some(surface_id) = self.window(window_id).map(|window| window.root_surface_id) else {
            return false;
        };
        self.toggle_root_window_mode(
            surface_id,
            ToplevelMode::Maximized,
            WindowModeRequestSource::Decoration,
        )
    }

    pub(in crate::compositor) fn set_foreign_toplevel_fullscreen(
        &mut self,
        window_id: WindowId,
        fullscreen: bool,
    ) -> bool {
        let Some(window) = self.window(window_id) else {
            return false;
        };
        if (window.state.mode() == ToplevelMode::Fullscreen) == fullscreen {
            return false;
        }
        let surface_id = window.root_surface_id;
        if !fullscreen && let Some(window) = self.toplevel_window_state_mut(surface_id) {
            window.override_client_fullscreen_request();
        }
        self.toggle_root_window_mode(
            surface_id,
            ToplevelMode::Fullscreen,
            WindowModeRequestSource::ControlPlane,
        )
    }

    pub(in crate::compositor) fn toggle_fullscreen_focused_window(&mut self) -> bool {
        let Some(surface_id) = self.focused_root_surface_id() else {
            return false;
        };
        if let Some(window) = self.toplevel_window_state_mut(surface_id)
            && window.mode() == ToplevelMode::Fullscreen
        {
            // Clients can reassert their fullscreen request when focus returns.
            window.override_client_fullscreen_request();
        }
        self.toggle_root_window_mode(
            surface_id,
            ToplevelMode::Fullscreen,
            WindowModeRequestSource::CompositorShortcut,
        )
    }

    pub(in crate::compositor) fn minimize_root_window(&mut self, surface_id: u32) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        self.minimize_desktop_window(window_id)
    }

    pub(in crate::compositor) fn minimize_desktop_window(&mut self, window_id: WindowId) -> bool {
        if self
            .window(window_id)
            .is_some_and(|window| !window.is_normal_x11_role())
        {
            return false;
        }
        let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
        else {
            return false;
        };
        if self
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized())
        {
            return false;
        }
        let lifecycle_scene_node_id = self.scene_node_id_for_window_group(window_id);
        let has_active_lifecycle = lifecycle_scene_node_id
            .and_then(|scene_node_id| {
                self.presentation_animator.active_retained_visual(
                    scene_node_id,
                    crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
                )
            })
            .is_some();
        let active_lifecycle_visual_group = lifecycle_scene_node_id
            .filter(|_| has_active_lifecycle)
            .and_then(|scene_node_id| self.lifecycle_visual_group_for_scene_node(scene_node_id));
        let minimize_effect =
            self.lifecycle_effect_kind_for_window(window_id, LifecycleDirection::Minimize);
        let (presented_source_client_rect, canonical_client_rect, lifecycle_effect_scene) =
            if has_active_lifecycle {
                (None, None, ResolvedEffectScene::default())
            } else if minimize_effect.is_some() {
                let presented_source_client_rect =
                    self.lifecycle_minimize_source_rect(root_surface_id);
                let canonical_client_rect = self.lifecycle_window_rect(root_surface_id);
                let effect_scene = self.resolved_effect_scene_for_lifecycle_root(root_surface_id);
                let effect_scene = match (presented_source_client_rect, canonical_client_rect) {
                    (Some(source), Some(full_window)) => {
                        Self::map_effect_scene_to_presentation(&effect_scene, full_window, source)
                    }
                    _ => effect_scene,
                };
                (
                    presented_source_client_rect,
                    canonical_client_rect,
                    effect_scene,
                )
            } else {
                (None, None, ResolvedEffectScene::default())
            };
        let scene_effect = self.window_is_visible_in_active_scene(window_id);
        let tiled_location = self
            .window(window_id)
            .and_then(|window| window.management)
            .filter(|management| management.layout() == LayoutMembership::Tiled)
            .map(|management| management.location());
        self.trace_x11_mapping_state(window_id, "minimize_requested");
        let lifecycle_visible_geometry = if !has_active_lifecycle && minimize_effect.is_some() {
            self.lifecycle_visible_surface_geometry_for_root(
                root_surface_id,
                &self.renderable_surfaces,
            )
        } else {
            Vec::new()
        };
        let lifecycle_visible_bounds = lifecycle_visible_geometry
            .iter()
            .filter_map(|surface| surface.presentation_rect())
            .collect::<Vec<_>>();
        let lifecycle_decorations = if !has_active_lifecycle && minimize_effect.is_some() {
            self.native_decoration_render_instances_for_scale(&self.renderable_surfaces, 1.0)
                .into_iter()
                .filter(|decoration| decoration.root_surface_id() == root_surface_id)
                .collect()
        } else {
            Vec::new()
        };
        self.clear_resize_state_for_surfaces_with_reason(
            &[root_surface_id],
            WindowInteractionEndReason::ExplicitCancel,
        );
        if let Some(location) = tiled_location {
            self.cancel_tiled_resize_for_location(
                location,
                WindowInteractionEndReason::ExplicitCancel,
            );
        }
        self.clear_fullscreen_presentation_owner(root_surface_id);

        let precapture_preparation = if !has_active_lifecycle && minimize_effect.is_some() {
            Some(self.capture_lifecycle_precapture_source(window_id, root_surface_id))
        } else {
            None
        };

        let mut minimized_surfaces = Vec::new();
        let mut visible_surfaces = Vec::with_capacity(self.renderable_surfaces.len());
        for surface in self.renderable_surfaces.drain(..) {
            if self.surface_topology.root_surface_id(surface.surface_id) == root_surface_id {
                minimized_surfaces.push(surface);
            } else {
                visible_surfaces.push(surface);
            }
        }
        self.renderable_surfaces = visible_surfaces;
        self.rebuild_renderable_surface_index();

        let x11_window = self
            .window(window_id)
            .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)));
        if minimized_surfaces.is_empty() && !x11_window {
            self.reconcile_idle_inhibition();
            return false;
        }

        let layout_batch = scene_effect && tiled_location.is_some();
        if layout_batch {
            self.begin_layout_reflow_batch();
        }

        let lifecycle_visual_group = if has_active_lifecycle {
            None
        } else if minimize_effect.is_some() {
            presented_source_client_rect
                .zip(canonical_client_rect)
                .and_then(|(presented_source, canonical_client)| {
                    let decoration_bounds = lifecycle_decorations
                        .iter()
                        .find(|decoration| decoration.root_surface_id() == root_surface_id)
                        .and_then(|decoration| {
                            let (x, y, width, height) = decoration.scene_snapshot().bounds();
                            PresentationRect::new(
                                f64::from(x),
                                f64::from(y),
                                f64::from(width),
                                f64::from(height),
                            )
                        });
                    let visual = canonical_visual_rect(
                        canonical_client,
                        lifecycle_visible_bounds,
                        decoration_bounds,
                    )?;
                    let presented_visual =
                        presented_visual_rect(canonical_client, visual, presented_source)?;
                    let target = self.resolve_lifecycle_target(window_id, presented_visual)?;
                    LifecycleVisualGroup::from_resolved_effect_bounds(
                        minimize_effect?,
                        canonical_client,
                        visual,
                        presented_source,
                        target,
                        self.output_size.width,
                        self.output_size.height,
                    )
                })
        } else {
            None
        };
        if let Some(visual_group) = lifecycle_visual_group.as_ref() {
            self.trace_lifecycle_geometry_source(
                "minimize",
                window_id,
                root_surface_id,
                &lifecycle_visible_geometry,
                visual_group,
            );
        }

        if let Some(window) = self.window_mut(window_id) {
            window.state.minimize(minimized_surfaces);
            let target_group = lifecycle_visual_group.or(active_lifecycle_visual_group);
            window
                .state
                .set_minimized_lifecycle_target(target_group.map(|group| {
                    ResolvedLifecycleTarget {
                        rect: group.anchor_rect,
                        provenance: group.anchor_provenance,
                    }
                }));
        }
        self.cancel_pending_normal_restore(root_surface_id, "window_minimized");
        self.begin_lifecycle_minimize_with_preparation(
            window_id,
            root_surface_id,
            presented_source_client_rect,
            canonical_client_rect,
            lifecycle_visual_group,
            lifecycle_effect_scene,
            lifecycle_decorations,
            precapture_preparation,
        );
        self.queue_x11_mapping_transition(window_id, false);
        self.refresh_active_scene_surface_order();
        self.deactivate_pointer_constraints_for_departing_window_ids(
            &[window_id],
            PointerConstraintDeactivationReason::WindowMinimized,
        );
        self.mark_astrea_toplevel_dirty(window_id);
        if self.focused_root_surface_id() == Some(root_surface_id) {
            self.focused_surface = None;
            self.focused_window_id = None;
            self.clear_keyboard_focus();
            if self.pointer_surface.as_ref().is_some_and(|surface| {
                self.root_surface_id_for_surface(compositor_surface_id(surface)) == root_surface_id
            }) {
                self.clear_pointer_focus();
            }
        }
        self.queue_backend_state(window_id);
        self.focus_topmost_renderable_toplevel();
        self.reconcile_idle_inhibition();
        if let Some(location) = tiled_location {
            let _ = self.reflow_tiled_location(location);
        }
        self.advance_render_generation_with_scene_effect(
            RenderGenerationCause::WindowMinimize,
            scene_effect,
        );
        if layout_batch {
            let _ = self.finish_layout_reflow_batch();
        }
        true
    }

    pub(in crate::compositor) fn restore_minimized_root_window(&mut self, surface_id: u32) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        self.restore_minimized_desktop_window(window_id)
    }

    pub(in crate::compositor) fn restore_minimized_desktop_window(
        &mut self,
        window_id: WindowId,
    ) -> bool {
        self.restore_minimized_desktop_window_with_source(window_id, None)
    }

    fn restore_minimized_desktop_window_with_source(
        &mut self,
        window_id: WindowId,
        source: Option<PendingXwaylandRestoreSource>,
    ) -> bool {
        if !self.restore_minimized_desktop_window_contents(window_id, source) {
            return false;
        }
        let _ = self.focus_desktop_window(window_id, WindowFocusReason::Restore);
        true
    }

    fn window_has_active_lifecycle(&self, window_id: WindowId) -> bool {
        self.scene_node_id_for_window_group(window_id)
            .and_then(|scene_node_id| {
                self.presentation_animator.active_retained_visual(
                    scene_node_id,
                    crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
                )
            })
            .is_some()
    }

    fn resolve_pending_xwayland_restore_source(
        &self,
        pending: PendingXwaylandRestore,
    ) -> PendingXwaylandRestoreReadiness {
        let canonical_geometry = self
            .window(pending.window_id)
            .and_then(|window| window.x11_geometry.map(|geometry| geometry.frame));
        let waiting = |reason, surface_id, expected_rect, source| {
            PendingXwaylandRestoreReadiness::Waiting(PendingXwaylandRestoreWait::new(
                reason,
                surface_id,
                canonical_geometry,
                expected_rect,
                source,
            ))
        };
        let Some(window) = self.window(pending.window_id) else {
            return waiting(
                PendingXwaylandRestoreWaitReason::WrongSurfaceIdentity,
                None,
                None,
                None,
            );
        };
        if window.id != pending.window_id
            || window.backend != WindowBackend::X11(pending.handle)
            || self.window_by_x11_handle.get(&pending.handle) != Some(&pending.window_id)
        {
            return waiting(
                PendingXwaylandRestoreWaitReason::WrongSurfaceIdentity,
                window.x11_surface_id,
                None,
                None,
            );
        }
        let Some(surface_id) = window.x11_surface_id else {
            return waiting(
                PendingXwaylandRestoreWaitReason::NoAssociatedSurface,
                None,
                None,
                None,
            );
        };
        if window.root_surface_id != surface_id
            || self.window_by_root_surface.get(&surface_id) != Some(&pending.window_id)
        {
            return waiting(
                PendingXwaylandRestoreWaitReason::WrongSurfaceIdentity,
                Some(surface_id),
                None,
                None,
            );
        }
        let Some(xwayland_surface) = self.xwayland.surface_states.get(&surface_id) else {
            return waiting(
                PendingXwaylandRestoreWaitReason::WrongGeneration,
                Some(surface_id),
                None,
                None,
            );
        };
        if xwayland_surface.generation != pending.handle.generation()
            || !xwayland_surface.association_object_alive
        {
            return waiting(
                PendingXwaylandRestoreWaitReason::WrongGeneration,
                Some(surface_id),
                None,
                None,
            );
        }
        let Some(geometry) = window.x11_geometry else {
            return waiting(
                PendingXwaylandRestoreWaitReason::MissingAuthoritativeGeometry,
                Some(surface_id),
                None,
                None,
            );
        };
        let canonical_geometry = geometry.frame;
        let canonical_client_rect = match pending_xwayland_restore_canonical_rect(
            canonical_geometry,
            window.x11_materialized_client_rect,
        ) {
            Ok(rect) => rect,
            Err(reason) => {
                return waiting(
                    reason,
                    Some(surface_id),
                    window.x11_materialized_client_rect,
                    window.state.minimized_root_surface(surface_id),
                );
            }
        };
        let Some(source) = window.state.minimized_root_surface(surface_id) else {
            return waiting(
                PendingXwaylandRestoreWaitReason::NoCommittedContent,
                Some(surface_id),
                Some(canonical_client_rect),
                None,
            );
        };
        if source.placement.parent_surface_id.is_some()
            || source
                .render_placement
                .is_some_and(|placement| placement.parent_surface_id.is_some())
        {
            return waiting(
                PendingXwaylandRestoreWaitReason::ParentRelativeSource,
                Some(surface_id),
                Some(canonical_client_rect),
                Some(source),
            );
        }
        let buffer_size = source.buffer_size();
        if source.width != canonical_client_rect.width() as u32
            || source.height != canonical_client_rect.height() as u32
            || source.width != canonical_geometry.width
            || source.height != canonical_geometry.height
            || source.render_target_size.is_some_and(|target| {
                target.width != source.width || target.height != source.height
            })
        {
            return waiting(
                PendingXwaylandRestoreWaitReason::GeometryMismatch,
                Some(surface_id),
                Some(canonical_client_rect),
                Some(source),
            );
        }
        PendingXwaylandRestoreReadiness::Ready(PendingXwaylandRestoreSource {
            window_id: pending.window_id,
            handle: pending.handle,
            surface_id,
            generation: xwayland_surface.generation,
            canonical_geometry,
            canonical_client_rect,
            committed_client_rect: canonical_client_rect,
            logical_width: source.width,
            logical_height: source.height,
            buffer_size,
        })
    }

    fn lifecycle_client_rect_for_surface(
        &self,
        window_id: WindowId,
        surface_id: u32,
        minimized: bool,
    ) -> Option<PresentationRect> {
        let source = self.window(window_id).and_then(|window| {
            if minimized {
                window.state.minimized_root_surface(surface_id)
            } else {
                self.renderable_surface(surface_id)
            }
        })?;
        PresentationRect::new(
            f64::from(source.x),
            f64::from(source.y),
            f64::from(source.width),
            f64::from(source.height),
        )
    }

    pub(in crate::compositor) fn trace_pending_xwayland_restore_cancelled(
        &self,
        pending: PendingXwaylandRestore,
        reason: PendingXwaylandRestoreCancellationReason,
    ) {
        if !matches!(
            std::env::var("ASTREA_LIFECYCLE_DIAGNOSTICS").as_deref(),
            Ok("1" | "true" | "on")
        ) {
            return;
        }
        eprintln!(
            "typhon.lifecycle_xwayland_restore event=cancelled window_id={:?} xid={} generation={} reason={} repeated_waits_suppressed={}",
            pending.window_id,
            pending.handle.xid(),
            pending.handle.generation().get(),
            reason.as_str(),
            pending.suppressed_source_wait_count,
        );
    }

    fn trace_pending_xwayland_restore_source_wait(
        &mut self,
        pending: PendingXwaylandRestore,
        wait: PendingXwaylandRestoreWait,
    ) {
        if !lifecycle_diagnostics_enabled() {
            return;
        }
        let fingerprint = pending_xwayland_restore_wait_fingerprint(wait);
        let Some(repeated_waits_suppressed) = self
            .pending_xwayland_restores
            .get_mut(&pending.window_id)
            .filter(|current| current.handle == pending.handle)
            .and_then(|current| {
                record_pending_xwayland_restore_wait(
                    &mut current.last_source_wait_fingerprint,
                    &mut current.suppressed_source_wait_count,
                    fingerprint,
                )
            })
        else {
            return;
        };
        let expected = lifecycle_rect_diagnostic_fields("expected", wait.expected_rect);
        let candidate =
            lifecycle_rect_diagnostic_fields("candidate_materialized", wait.committed_rect);
        let canonical_placement =
            lifecycle_placement_diagnostic_fields("canonical", wait.canonical_placement);
        let source_placement =
            lifecycle_placement_diagnostic_fields("source", wait.source_placement);
        let (canonical_width, canonical_height) = wait.canonical_geometry.map_or_else(
            || ("unavailable".to_owned(), "unavailable".to_owned()),
            |geometry| (geometry.width.to_string(), geometry.height.to_string()),
        );
        let (source_x, source_y) = wait.source_offset.map_or_else(
            || ("unavailable".to_owned(), "unavailable".to_owned()),
            |(x, y)| (x.to_string(), y.to_string()),
        );
        let (logical_width, logical_height) = wait
            .logical_size
            .map_or(("none".to_owned(), "none".to_owned()), |(width, height)| {
                (width.to_string(), height.to_string())
            });
        let (buffer_width, buffer_height) = wait
            .buffer_size
            .map_or(("none".to_owned(), "none".to_owned()), |size| {
                (size.width.to_string(), size.height.to_string())
            });
        eprintln!(
            "typhon.lifecycle_xwayland_restore event=source_wait window_id={:?} xid={} generation={} surface_id={} reason={} {canonical_placement} canonical_width={canonical_width} canonical_height={canonical_height} {source_placement} source_x={source_x} source_y={source_y} {expected} {candidate} logical_width={logical_width} logical_height={logical_height} buffer_width={buffer_width} buffer_height={buffer_height} repeated_waits_suppressed={repeated_waits_suppressed}",
            pending.window_id,
            pending.handle.xid(),
            pending.handle.generation().get(),
            wait.surface_id
                .map_or_else(|| "none".to_owned(), |surface_id| surface_id.to_string()),
            wait.reason.as_str(),
        );
    }

    fn trace_pending_xwayland_restore_source_ready(
        &self,
        source: PendingXwaylandRestoreSource,
        repeated_waits_suppressed: u64,
    ) {
        self.trace_x11_mapping_state(source.window_id, "restore_source_ready");
        if !lifecycle_diagnostics_enabled() {
            return;
        }
        let canonical =
            lifecycle_rect_diagnostic_fields("canonical", Some(source.canonical_client_rect));
        let committed =
            lifecycle_rect_diagnostic_fields("source", Some(source.committed_client_rect));
        eprintln!(
            "typhon.lifecycle_xwayland_restore event=source_ready window_id={:?} xid={} generation={} surface_id={} source_generation={} {canonical} {committed} logical_width={} logical_height={} buffer_width={} buffer_height={} frame_width={} frame_height={} repeated_waits_suppressed={repeated_waits_suppressed}",
            source.window_id,
            source.handle.xid(),
            source.handle.generation().get(),
            source.surface_id,
            source.generation.get(),
            source.logical_width,
            source.logical_height,
            source.buffer_size.width,
            source.buffer_size.height,
            source.canonical_geometry.width,
            source.canonical_geometry.height,
        );
    }

    fn trace_pending_xwayland_restore_lifecycle_geometry(
        &self,
        source: PendingXwaylandRestoreSource,
        visual_group: LifecycleVisualGroup,
    ) {
        if !lifecycle_diagnostics_enabled() {
            return;
        }
        eprintln!(
            "typhon.lifecycle_xwayland_restore event=lifecycle_geometry window_id={:?} xid={} generation={} surface_id={} canonical_client_rect=({:.1},{:.1},{:.1},{:.1}) presented_source_client_rect=({:.1},{:.1},{:.1},{:.1}) canonical_visual_rect=({:.1},{:.1},{:.1},{:.1}) presented_source_visual_rect=({:.1},{:.1},{:.1},{:.1}) anchor_rect=({:.1},{:.1},{:.1},{:.1})",
            source.window_id,
            source.handle.xid(),
            source.handle.generation().get(),
            source.surface_id,
            visual_group.canonical_client_rect.x(),
            visual_group.canonical_client_rect.y(),
            visual_group.canonical_client_rect.width(),
            visual_group.canonical_client_rect.height(),
            visual_group.presented_source_client_rect.x(),
            visual_group.presented_source_client_rect.y(),
            visual_group.presented_source_client_rect.width(),
            visual_group.presented_source_client_rect.height(),
            visual_group.canonical_visual_rect.x(),
            visual_group.canonical_visual_rect.y(),
            visual_group.canonical_visual_rect.width(),
            visual_group.canonical_visual_rect.height(),
            visual_group.presented_source_visual_rect.x(),
            visual_group.presented_source_visual_rect.y(),
            visual_group.presented_source_visual_rect.width(),
            visual_group.presented_source_visual_rect.height(),
            visual_group.anchor_rect.x(),
            visual_group.anchor_rect.y(),
            visual_group.anchor_rect.width(),
            visual_group.anchor_rect.height(),
        );
    }

    fn trace_x11_mapping_state(&self, window_id: WindowId, event: &'static str) {
        if !lifecycle_diagnostics_enabled() {
            return;
        }
        let Some(window) = self.window(window_id) else {
            return;
        };
        let WindowBackend::X11(handle) = window.backend else {
            return;
        };
        let geometry = window.x11_geometry.map(|state| state.client);
        let [left, right, top, bottom] = self.x11_decoration_frame_extents(handle);
        eprintln!(
            "typhon.x11_mapping event={event} window_id={} xid={} generation={} surface_id={} logical_minimized={} pending_restore={} frame_extents_left={} frame_extents_right={} frame_extents_top={} frame_extents_bottom={} managed_x={} managed_y={} managed_width={} managed_height={}",
            window_id.get(),
            handle.xid(),
            handle.generation().get(),
            window
                .x11_surface_id
                .map_or_else(|| "none".to_owned(), |surface_id| surface_id.to_string()),
            window.state.is_minimized(),
            self.pending_xwayland_restores.contains_key(&window_id),
            left,
            right,
            top,
            bottom,
            geometry.map_or_else(|| "none".to_owned(), |value| value.x.to_string()),
            geometry.map_or_else(|| "none".to_owned(), |value| value.y.to_string()),
            geometry.map_or_else(|| "none".to_owned(), |value| value.width.to_string()),
            geometry.map_or_else(|| "none".to_owned(), |value| value.height.to_string()),
        );
    }

    fn queue_x11_mapping_transition(&mut self, window_id: WindowId, mapped: bool) {
        let Some(window) = self.window(window_id) else {
            return;
        };
        let WindowBackend::X11(_) = window.backend else {
            return;
        };
        let mode = window.state.mode();
        self.backend_commands.push(
            crate::compositor::window_backend::WindowBackendCommand::PublishState {
                window: window_id,
                mode,
                minimized: !mapped,
                activated: mapped && self.focused_window_id == Some(window_id),
            },
        );
        self.backend_commands.push(
            crate::compositor::window_backend::WindowBackendCommand::SetMapped {
                window: window_id,
                mapped,
            },
        );
        if mapped {
            self.trace_x11_mapping_state(window_id, "frame_extents_at_map");
        }
        self.trace_x11_mapping_state(
            window_id,
            if mapped {
                "wm_map_queued"
            } else {
                "wm_unmap_queued"
            },
        );
    }

    fn defer_xwayland_restore_until_source(
        &mut self,
        window_id: WindowId,
        handle: crate::xwayland::X11WindowHandle,
    ) -> bool {
        if self.pending_xwayland_restores.contains_key(&window_id) {
            return true;
        }
        let minimized_target = self
            .window(window_id)
            .and_then(|window| window.state.minimized_lifecycle_target());
        self.pending_xwayland_restores.insert(
            window_id,
            PendingXwaylandRestore {
                window_id,
                handle,
                minimized_target,
                last_source_wait_fingerprint: None,
                suppressed_source_wait_count: 0,
            },
        );
        if lifecycle_diagnostics_enabled() {
            eprintln!(
                "typhon.lifecycle_xwayland_restore event=pending window_id={window_id:?} xid={} generation={} reason=source_not_ready",
                handle.xid(),
                handle.generation().get(),
            );
        }
        true
    }

    pub(in crate::compositor) fn complete_pending_xwayland_restore_for_surface(
        &mut self,
        surface_id: u32,
    ) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        let Some(pending) = self.pending_xwayland_restores.get(&window_id).copied() else {
            return false;
        };
        let matches_identity = self.window(window_id).is_some_and(|window| {
            window.id == pending.window_id
                && window.root_surface_id == surface_id
                && window.x11_surface_id == Some(surface_id)
                && window.backend == WindowBackend::X11(pending.handle)
                && self.window_by_x11_handle.get(&pending.handle) == Some(&window_id)
        });
        if !matches_identity {
            if let Some(pending) = self.pending_xwayland_restores.remove(&window_id) {
                self.trace_pending_xwayland_restore_cancelled(
                    pending,
                    PendingXwaylandRestoreCancellationReason::AssociationIdentityMismatch,
                );
            }
            return false;
        }
        match self.resolve_pending_xwayland_restore_source(pending) {
            PendingXwaylandRestoreReadiness::Waiting(wait) => {
                self.trace_pending_xwayland_restore_source_wait(pending, wait);
                false
            }
            PendingXwaylandRestoreReadiness::Ready(source) => {
                self.trace_pending_xwayland_restore_source_ready(
                    source,
                    pending.suppressed_source_wait_count,
                );
                let restored =
                    self.restore_minimized_desktop_window_with_source(window_id, Some(source));
                if restored {
                    self.complete_pending_x11_activation(source.handle);
                }
                restored
            }
        }
    }

    /// Like macOS, a minimized window comes back where the user is now, not
    /// on the workspace it was minimized from: its family moves onto the
    /// active workspace before the restore animation plays there.
    fn bring_minimized_window_to_active_workspace(&mut self, window_id: WindowId) {
        let Some(window) = self.window(window_id) else {
            return;
        };
        if !window.state.is_minimized() {
            return;
        }
        let Some(WorkspaceLocation::Regular(workspace)) =
            window.management.map(|management| management.location())
        else {
            return;
        };
        let active = self.active_workspace();
        if workspace != active {
            let _ = self.move_window_family_to_workspace(window_id, active);
        }
    }

    /// Restores a minimized floating window without the restore animation,
    /// with the top left of its visible frame at the logical point `(x, y)`,
    /// as if it had been dragged out of the Dock and dropped there. Windows
    /// that cannot be placed freely restore normally.
    pub(in crate::compositor) fn restore_minimized_desktop_window_at(
        &mut self,
        window_id: WindowId,
        x: i32,
        y: i32,
    ) -> bool {
        let placeable = self.window(window_id).is_some_and(|window| {
            window.state.is_minimized()
                && matches!(window.backend, WindowBackend::Xdg(_))
                && window.state.mode() == ToplevelMode::Normal
                && window
                    .management
                    .is_some_and(|management| management.layout() == LayoutMembership::Floating)
        }) && !self.window_has_active_lifecycle(window_id);
        if !placeable {
            return self.restore_minimized_desktop_window(window_id);
        }
        // The shell sized its ghost from the minimized snapshot, whose rect is
        // the visible frame including server-side decorations. Without one,
        // the preview was the bare surface tree, matching the client rect.
        let frame_origin = self.window(window_id).and_then(|window| {
            window.state.minimized_visual_snapshot().map(|snapshot| {
                (
                    snapshot.source_visual_rect.x(),
                    snapshot.source_visual_rect.y(),
                )
            })
        });
        if !self.restore_minimized_desktop_window_contents_with_effect(window_id, None, false) {
            return false;
        }
        if let Some(root_surface_id) = self.window(window_id).map(|window| window.root_surface_id)
            && let Some(geometry) = self
                .current_visual_root_window_geometry(root_surface_id)
                .or_else(|| self.current_root_window_geometry(root_surface_id))
            && let Some((frame_x, frame_y)) = frame_origin.or_else(|| {
                self.presentation_rect_for_geometry(root_surface_id, geometry)
                    .map(|visual| (visual.x(), visual.y()))
            })
        {
            let dx = x - frame_x.round() as i32;
            let dy = y - frame_y.round() as i32;
            if dx != 0 || dy != 0 {
                let _ = self.set_surface_placement_with_cause(
                    root_surface_id,
                    SurfacePlacement {
                        local_x: geometry.placement.local_x + dx,
                        local_y: geometry.placement.local_y + dy,
                        ..geometry.placement
                    },
                    RenderGenerationCause::WindowMove,
                );
            }
        }
        let _ = self.focus_desktop_window(window_id, WindowFocusReason::Restore);
        true
    }

    fn restore_minimized_desktop_window_contents(
        &mut self,
        window_id: WindowId,
        resolved_xwayland_source: Option<PendingXwaylandRestoreSource>,
    ) -> bool {
        self.restore_minimized_desktop_window_contents_with_effect(
            window_id,
            resolved_xwayland_source,
            true,
        )
    }

    fn restore_minimized_desktop_window_contents_with_effect(
        &mut self,
        window_id: WindowId,
        resolved_xwayland_source: Option<PendingXwaylandRestoreSource>,
        animate: bool,
    ) -> bool {
        self.bring_minimized_window_to_active_workspace(window_id);
        let Some((root_surface_id, x11_surface_id)) = self
            .window(window_id)
            .map(|window| (window.root_surface_id, window.x11_surface_id))
        else {
            return false;
        };
        let is_minimized = self
            .window(window_id)
            .is_some_and(|window| window.state.is_minimized());
        if is_minimized {
            self.trace_x11_mapping_state(window_id, "restore_requested");
        }
        if is_minimized && !self.pending_xwayland_restores.contains_key(&window_id) {
            self.queue_x11_mapping_transition(window_id, true);
        }
        let xwayland_restore_source = if let Some(source) = resolved_xwayland_source {
            let source_matches_current_state = self.window(window_id).is_some_and(|window| {
                window.id == source.window_id
                    && window.root_surface_id == source.surface_id
                    && window.x11_surface_id == Some(source.surface_id)
                    && window.backend == WindowBackend::X11(source.handle)
                    && window
                        .x11_geometry
                        .is_some_and(|geometry| geometry.frame == source.canonical_geometry)
                    && window.x11_materialized_client_rect == Some(source.canonical_client_rect)
                    && self
                        .xwayland
                        .surface_states
                        .get(&source.surface_id)
                        .is_some_and(|surface| surface.generation == source.generation)
            });
            if !source_matches_current_state || root_surface_id != source.surface_id {
                return false;
            }
            Some(source)
        } else if let Some(window) = self.window(window_id)
            && window.kind == DesktopWindowKind::Managed
            && window.is_normal_x11_role()
            && window.state.is_minimized()
            && !self.window_has_active_lifecycle(window_id)
            && let WindowBackend::X11(handle) = window.backend
        {
            let pending = if let Some(pending) = self.pending_xwayland_restores.get(&window_id) {
                if pending.window_id != window_id || pending.handle != handle {
                    if let Some(pending) = self.pending_xwayland_restores.remove(&window_id) {
                        self.trace_pending_xwayland_restore_cancelled(
                            pending,
                            PendingXwaylandRestoreCancellationReason::AssociationIdentityMismatch,
                        );
                    }
                    return false;
                }
                *pending
            } else {
                PendingXwaylandRestore {
                    window_id,
                    handle,
                    minimized_target: window.state.minimized_lifecycle_target(),
                    last_source_wait_fingerprint: None,
                    suppressed_source_wait_count: 0,
                }
            };
            match self.resolve_pending_xwayland_restore_source(pending) {
                PendingXwaylandRestoreReadiness::Ready(source) => {
                    self.trace_pending_xwayland_restore_source_ready(
                        source,
                        pending.suppressed_source_wait_count,
                    );
                    Some(source)
                }
                PendingXwaylandRestoreReadiness::Waiting(wait) => {
                    let _ = self.defer_xwayland_restore_until_source(window_id, handle);
                    let pending = self
                        .pending_xwayland_restores
                        .get(&window_id)
                        .copied()
                        .unwrap_or(pending);
                    self.trace_pending_xwayland_restore_source_wait(pending, wait);
                    return true;
                }
            }
        } else {
            None
        };
        if let Some(pending) = self.pending_xwayland_restores.remove(&window_id) {
            if self.window(window_id).is_some_and(|window| {
                window.backend == WindowBackend::X11(pending.handle)
                    && window.id == pending.window_id
            }) {
                if let Some(window) = self.window_mut(window_id) {
                    window
                        .state
                        .set_minimized_lifecycle_target(pending.minimized_target);
                }
            } else {
                return false;
            }
        }
        let minimized_visual_snapshot = self
            .window(window_id)
            .and_then(|window| window.state.minimized_visual_snapshot());
        let Some(mut minimized_surfaces) = self
            .window_mut(window_id)
            .and_then(|window| window.state.restore_minimized())
        else {
            return false;
        };

        if let Some(source) = xwayland_restore_source {
            let canonical_x = source.canonical_client_rect.x().round() as i32;
            let canonical_y = source.canonical_client_rect.y().round() as i32;
            if let Some(root) = minimized_surfaces
                .iter_mut()
                .find(|surface| surface.surface_id == source.surface_id)
            {
                root.render_placement = Some(SurfacePlacement::absolute_root_at(
                    canonical_x.saturating_sub(root.x),
                    canonical_y.saturating_sub(root.y),
                ));
            }
        }

        for surface in minimized_surfaces {
            self.append_renderable_surface(surface);
        }
        if self
            .window(window_id)
            .is_some_and(|window| window.state.mode() == ToplevelMode::Fullscreen)
        {
            self.set_fullscreen_presentation_owner(root_surface_id);
        }
        self.refresh_active_scene_surface_order();
        if let Some(surface_id) = x11_surface_id {
            let _ = self.adopt_current_xwayland_surface_content(surface_id);
            if let Some(source) = xwayland_restore_source
                && let Some(root) = self
                    .renderable_surfaces
                    .iter_mut()
                    .find(|surface| surface.surface_id == source.surface_id)
            {
                let canonical_x = source.canonical_client_rect.x().round() as i32;
                let canonical_y = source.canonical_client_rect.y().round() as i32;
                root.render_placement = Some(SurfacePlacement::absolute_root_at(
                    canonical_x.saturating_sub(root.x),
                    canonical_y.saturating_sub(root.y),
                ));
                self.refresh_active_scene_surface_tree(source.surface_id);
            }
        }
        self.queue_backend_state(window_id);
        self.mark_astrea_toplevel_dirty(window_id);
        self.reconcile_idle_inhibition();
        let scene_effect = self.window_is_visible_in_active_scene(window_id);
        let tiled_location = self
            .window(window_id)
            .and_then(|window| window.management)
            .filter(|management| management.layout() == LayoutMembership::Tiled)
            .map(|management| management.location());
        let layout_batch = scene_effect && tiled_location.is_some();
        if layout_batch {
            self.begin_layout_reflow_batch();
        }
        if let Some(location) = tiled_location {
            let _ = self.reflow_tiled_location(location);
        }
        self.advance_render_generation_with_scene_effect(
            RenderGenerationCause::WindowRestore,
            scene_effect,
        );
        if layout_batch {
            let _ = self.finish_layout_reflow_batch();
        }
        let lifecycle_scene_node_id = self.scene_node_id_for_window_group(window_id);
        let has_active_lifecycle = lifecycle_scene_node_id
            .and_then(|scene_node_id| {
                self.presentation_animator.active_retained_visual(
                    scene_node_id,
                    crate::presentation_animation::PresentationRetainedVisualKind::WindowLifecycle,
                )
            })
            .is_some();
        let restore_effect = if animate {
            self.lifecycle_effect_kind_for_window(window_id, LifecycleDirection::Restore)
        } else {
            None
        };
        let settled_visual_snapshot = (!has_active_lifecycle && restore_effect.is_some())
            .then_some(minimized_visual_snapshot)
            .flatten();
        let lifecycle_effect_scene = if has_active_lifecycle || restore_effect.is_none() {
            ResolvedEffectScene::default()
        } else {
            self.resolved_effect_scene_for_lifecycle_root(root_surface_id)
        };
        let lifecycle_decorations = if !has_active_lifecycle
            && restore_effect.is_some()
            && lifecycle_scene_node_id
                .and_then(|scene_node_id| self.lifecycle_visual_group_for_scene_node(scene_node_id))
                .is_none()
        {
            self.native_decoration_render_instances_for_scale(&self.renderable_surfaces, 1.0)
        } else {
            Vec::new()
        };
        let lifecycle_visible_geometry = if !has_active_lifecycle && restore_effect.is_some() {
            self.lifecycle_visible_surface_geometry_for_root(
                root_surface_id,
                &self.renderable_surfaces,
            )
        } else {
            Vec::new()
        };
        let lifecycle_visible_bounds = lifecycle_visible_geometry
            .iter()
            .filter_map(|surface| surface.presentation_rect())
            .collect::<Vec<_>>();
        let lifecycle_visual_group = if has_active_lifecycle {
            lifecycle_scene_node_id
                .and_then(|scene_node_id| self.lifecycle_visual_group_for_scene_node(scene_node_id))
        } else if restore_effect.is_none() {
            None
        } else {
            xwayland_restore_source
                .map(|source| source.canonical_client_rect)
                .or_else(|| self.lifecycle_window_rect(root_surface_id))
                .or_else(|| {
                    self.lifecycle_client_rect_for_surface(window_id, root_surface_id, false)
                })
                .and_then(|canonical_client| {
                    let decoration_bounds = lifecycle_decorations
                        .iter()
                        .find(|decoration| decoration.root_surface_id() == root_surface_id)
                        .and_then(|decoration| {
                            let (x, y, width, height) = decoration.scene_snapshot().bounds();
                            PresentationRect::new(
                                f64::from(x),
                                f64::from(y),
                                f64::from(width),
                                f64::from(height),
                            )
                        });
                    let visual = canonical_visual_rect(
                        canonical_client,
                        lifecycle_visible_bounds,
                        decoration_bounds,
                    )?;
                    let visual_group = if let Some(snapshot) = settled_visual_snapshot {
                        let target =
                            self.resolve_lifecycle_target(window_id, snapshot.source_visual_rect)?;
                        LifecycleVisualGroup::from_resolved_effect_bounds_with_source_visual_rect(
                            restore_effect?,
                            canonical_client,
                            visual,
                            snapshot.source_client_rect,
                            snapshot.source_visual_rect,
                            target,
                            (self.output_size.width, self.output_size.height),
                        )?
                    } else {
                        let presented_visual = presented_visual_rect(
                            canonical_client,
                            visual,
                            xwayland_restore_source
                                .map(|source| source.committed_client_rect)
                                .unwrap_or(canonical_client),
                        )?;
                        let target = self.resolve_lifecycle_target(window_id, presented_visual)?;
                        let presented_source_client = xwayland_restore_source
                            .map(|source| source.committed_client_rect)
                            .unwrap_or(canonical_client);
                        LifecycleVisualGroup::from_resolved_effect_bounds(
                            restore_effect?,
                            canonical_client,
                            visual,
                            presented_source_client,
                            target,
                            self.output_size.width,
                            self.output_size.height,
                        )?
                    };
                    if let Some(source) = xwayland_restore_source {
                        self.trace_pending_xwayland_restore_lifecycle_geometry(
                            source,
                            visual_group,
                        );
                    }
                    Some(visual_group)
                })
        };
        if let Some(visual_group) = lifecycle_visual_group.as_ref() {
            self.trace_lifecycle_geometry_source(
                "restore",
                window_id,
                root_surface_id,
                &lifecycle_visible_geometry,
                visual_group,
            );
        }
        if animate {
            self.begin_lifecycle_restore_with_source(
                window_id,
                root_surface_id,
                lifecycle_visual_group,
                lifecycle_effect_scene,
                lifecycle_decorations,
                settled_visual_snapshot.map(|snapshot| snapshot.resource_payload_id),
            );
        }
        let lifecycle_diagnostics_enabled = self.lifecycle_diagnostics_enabled();
        if let Some(window) = self.window_mut(window_id) {
            window.state.clear_minimized_lifecycle_target();
            let released_snapshot = window.state.clear_minimized_visual_snapshot();
            if let Some(snapshot) = released_snapshot
                && lifecycle_diagnostics_enabled
            {
                eprintln!(
                    "typhon.minimized_visual event=released window_id={} source_payload_id={} reason=restore_started_or_skipped",
                    window_id.get(),
                    snapshot.resource_payload_id.get(),
                );
            }
        }
        if let Some(snapshot) = settled_visual_snapshot
            && lifecycle_diagnostics_enabled
        {
            let destination = lifecycle_visual_group.map(|group| group.canonical_visual_rect);
            eprintln!(
                "typhon.minimized_visual event=restore_source window_id={} source_payload_id={} source_rect={:?} destination_rect={destination:?}",
                window_id.get(),
                snapshot.resource_payload_id.get(),
                snapshot.source_visual_rect,
            );
        }
        true
    }

    pub(in crate::compositor) fn complete_pending_x11_activation(
        &mut self,
        handle: X11WindowHandle,
    ) {
        let Some(pending) = self.pending_x11_activation else {
            return;
        };
        if pending.handle != handle {
            return;
        }
        if self.window_id_for_x11_handle(handle) != Some(pending.window_id) {
            self.pending_x11_activation = None;
            return;
        }
        self.pending_x11_activation = None;
        if self.activate_desktop_window(pending.window_id, WindowFocusReason::ShellActivation)
            == WindowActivationOutcome::Unavailable
            && self.pending_x11_activation.is_none()
        {
            // Keep the original activation intent when the retry could not
            // progress. A waiting XWayland restore may requeue the same
            // intent while the window remains minimized.
            self.pending_x11_activation = Some(pending);
        }
    }

    fn toggle_root_window_mode(
        &mut self,
        surface_id: u32,
        mode: ToplevelMode,
        source: WindowModeRequestSource,
    ) -> bool {
        let Some(window_id) = self.window_id_for_surface(surface_id) else {
            return false;
        };
        if self
            .window(window_id)
            .is_some_and(|window| !window.is_normal_x11_role())
        {
            return false;
        }
        let Some(current_mode) = self.window(window_id).map(|window| window.state.mode()) else {
            return false;
        };

        if matches!(
            self.window(window_id).map(|window| window.backend),
            Some(WindowBackend::X11(_))
        ) {
            return if current_mode == mode {
                self.restore_normal_root_window_from(surface_id, source)
            } else {
                self.set_root_window_mode_from(surface_id, mode, source)
            };
        }

        if current_mode == mode {
            if mode == ToplevelMode::Fullscreen {
                self.restore_after_fullscreen_root_window_from(surface_id, source)
            } else {
                self.restore_normal_root_window_from(surface_id, source)
            }
        } else {
            self.set_root_window_mode_from(surface_id, mode, source)
        }
    }

    pub(in crate::compositor) fn mode_transition_presentation(
        &self,
        root_surface_id: u32,
    ) -> ModeTransitionPresentation {
        if self.presented_window_geometry(root_surface_id).is_some() {
            ModeTransitionPresentation::Presented
        } else {
            ModeTransitionPresentation::Unpresented
        }
    }

    #[cfg(test)]
    pub(in crate::compositor) fn set_root_window_mode(
        &mut self,
        surface_id: u32,
        mode: ToplevelMode,
    ) -> bool {
        self.set_root_window_mode_from(surface_id, mode, WindowModeRequestSource::OtherInternal)
    }

    pub(in crate::compositor) fn set_root_window_mode_from(
        &mut self,
        surface_id: u32,
        mode: ToplevelMode,
        source: WindowModeRequestSource,
    ) -> bool {
        if self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .is_some_and(|window| !window.is_normal_x11_role())
        {
            return false;
        }
        if mode == ToplevelMode::Normal {
            return self.restore_normal_root_window_from(surface_id, source);
        }
        self.cancel_pending_normal_restore(surface_id, "conflicting_mode_transition");
        if let Some(window_id) = self.window_id_for_surface(surface_id)
            && mode != ToplevelMode::Normal
            && let Some(location) = self
                .window(window_id)
                .and_then(|window| window.management)
                .filter(|management| management.layout() == LayoutMembership::Tiled)
                .map(|management| management.location())
        {
            self.cancel_tiled_resize_for_location(
                location,
                WindowInteractionEndReason::ModeTransition,
            );
        }
        if let Some(window_id) = self.window_id_for_surface(surface_id)
            && matches!(
                self.window(window_id).map(|window| window.backend),
                Some(WindowBackend::X11(_))
            )
        {
            return self.transition_x11_window_mode_from_source(window_id, mode, false, source);
        }
        if !self.toplevel_surfaces.contains_key(&surface_id) {
            return false;
        }
        let previous_mode = self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.state.mode())
            .unwrap_or(ToplevelMode::Normal);
        if previous_mode == ToplevelMode::Fullscreen
            && mode != ToplevelMode::Fullscreen
            && let Some(window_id) = self.window_id_for_surface(surface_id)
        {
            self.leave_fullscreen_workspace(window_id);
        }
        let target_geometry = self.window_geometry_for_surface_mode(surface_id, mode);
        self.trace_window_mode_request(surface_id, mode, source, Some(target_geometry));
        if mode == ToplevelMode::Fullscreen && previous_mode != ToplevelMode::Fullscreen {
            self.prepare_workspace_presentation_for_fullscreen_entry(surface_id);
        }
        let source_geometry = self
            .current_visual_root_window_geometry(surface_id)
            .or_else(|| self.current_root_window_geometry(surface_id))
            .unwrap_or_else(|| WindowGeometry::new(self.surface_placement(surface_id), 0, 0));
        let presentation = self.mode_transition_presentation(surface_id);
        let window_open_was_active = self.window_open_presentation_active(surface_id);
        let instant_maximize_during_window_open =
            self.suppress_maximize_animation_for_active_window_open(surface_id, mode);
        let observed_normal_geometry =
            self.observed_normal_restore_geometry(surface_id, source_geometry.placement);
        self.clear_resize_state_for_surfaces_with_reason(
            &[surface_id],
            WindowInteractionEndReason::ModeTransition,
        );
        if self
            .toplevel_surfaces
            .get(&surface_id)
            .is_some_and(|toplevel| {
                self.window(toplevel.window_id)
                    .is_some_and(|window| window.state.is_minimized())
            })
        {
            self.restore_minimized_root_window(surface_id);
        }

        if let Some(window) = self.toplevel_window_state_mut(surface_id) {
            window.capture_restore_geometry(observed_normal_geometry);
            window.set_mode(mode);
        }
        if let Some(window_id) = self.window_id_for_surface(surface_id) {
            self.mark_astrea_toplevel_dirty(window_id);
            if mode == ToplevelMode::Fullscreen && previous_mode != ToplevelMode::Fullscreen {
                self.enter_fullscreen_workspace(window_id);
            }
        }

        let geometry = target_geometry;
        let states = mode.xdg_states();
        let configure_serial = self.send_configure_root_window_to(
            surface_id,
            ToplevelConfigureSize::Suggested {
                width: geometry.width,
                height: geometry.height,
            },
            states,
        );
        let configured = configure_serial.is_some();
        if mode == ToplevelMode::Fullscreen {
            self.set_fullscreen_presentation_owner(surface_id);
        } else {
            self.clear_fullscreen_presentation_owner(surface_id);
        }
        if mode == ToplevelMode::Fullscreen || previous_mode == ToplevelMode::Fullscreen {
            self.restack_for_window_raise_change();
        }
        self.set_surface_placement_with_cause(
            surface_id,
            geometry.placement,
            RenderGenerationCause::WindowMode,
        );
        let transition = if instant_maximize_during_window_open {
            VisualGeometryTransition::Immediate
        } else {
            mode_visual_transition(presentation, previous_mode, mode, source_geometry)
        };
        if instant_maximize_during_window_open {
            self.cancel_window_open_presentation_ownership(surface_id);
        }
        self.install_xdg_mode_transition_visual_geometry(
            surface_id,
            geometry,
            transition,
            configure_serial,
        );
        if !instant_maximize_during_window_open {
            self.retarget_window_open_after_mode_transition(
                surface_id,
                presentation,
                window_open_was_active,
            );
        }
        configured
    }

    #[cfg(test)]
    pub(in crate::compositor) fn restore_normal_root_window(&mut self, surface_id: u32) -> bool {
        self.restore_normal_root_window_from(surface_id, WindowModeRequestSource::OtherInternal)
    }

    /// Updates a pending maximization request while the client remains fullscreen.
    /// None means the normal (non-fullscreen) transition path should handle it.
    pub(in crate::compositor) fn update_fullscreen_return_mode_from_xdg(
        &mut self,
        surface_id: u32,
        return_mode: ToplevelMode,
    ) -> Option<bool> {
        if self.toplevel_window_state(surface_id)?.mode() != ToplevelMode::Fullscreen {
            return None;
        }
        self.toplevel_window_state_mut(surface_id)?
            .set_fullscreen_restore_mode(return_mode);
        let geometry = self.window_geometry_for_surface_mode(surface_id, ToplevelMode::Fullscreen);
        Some(
            self.send_configure_root_window_to(
                surface_id,
                ToplevelConfigureSize::Suggested {
                    width: geometry.width,
                    height: geometry.height,
                },
                ToplevelMode::Fullscreen.xdg_states(),
            )
            .is_some(),
        )
    }

    pub(in crate::compositor) fn restore_after_fullscreen_root_window_from(
        &mut self,
        surface_id: u32,
        source: WindowModeRequestSource,
    ) -> bool {
        let Some(window) = self.toplevel_window_state(surface_id) else {
            return false;
        };
        if window.mode() != ToplevelMode::Fullscreen {
            return self.configure_current_toplevel_mode(surface_id);
        }
        match window.fullscreen_restore_mode() {
            ToplevelMode::Maximized => {
                self.set_root_window_mode_from(surface_id, ToplevelMode::Maximized, source)
            }
            ToplevelMode::Normal | ToplevelMode::Fullscreen => {
                self.restore_normal_root_window_from(surface_id, source)
            }
        }
    }

    pub(in crate::compositor) fn configure_current_toplevel_mode(
        &mut self,
        surface_id: u32,
    ) -> bool {
        let Some(window) = self.toplevel_window_state(surface_id) else {
            return false;
        };
        let mode = window.mode();
        // A normal window keeps its size when a fullscreen request leaves its mode unchanged.
        let geometry = if mode == ToplevelMode::Normal {
            self.current_root_window_geometry(surface_id)
                .unwrap_or_else(|| self.window_geometry_for_surface_mode(surface_id, mode))
        } else {
            self.window_geometry_for_surface_mode(surface_id, mode)
        };
        self.send_configure_root_window_to(
            surface_id,
            ToplevelConfigureSize::Suggested {
                width: geometry.width,
                height: geometry.height,
            },
            mode.xdg_states(),
        )
        .is_some()
    }

    pub(in crate::compositor) fn restore_normal_root_window_from(
        &mut self,
        surface_id: u32,
        source: WindowModeRequestSource,
    ) -> bool {
        if let Some(window_id) = self.window_id_for_surface(surface_id)
            && matches!(
                self.window(window_id).map(|window| window.backend),
                Some(WindowBackend::X11(_))
            )
        {
            return self.transition_x11_window_mode_from_source(
                window_id,
                ToplevelMode::Normal,
                false,
                source,
            );
        }
        self.trace_window_mode_request(surface_id, ToplevelMode::Normal, source, None);
        self.restore_normal_root_window_with_transition(surface_id, None)
    }

    pub(in crate::compositor) fn restore_root_window_for_interaction(
        &mut self,
        surface_id: u32,
        geometry: WindowGeometry,
    ) -> bool {
        if let Some(window_id) = self.window_id_for_surface(surface_id)
            && matches!(
                self.window(window_id).map(|window| window.backend),
                Some(WindowBackend::X11(_))
            )
        {
            return self.transition_x11_window_mode_for_interaction(window_id, geometry);
        }
        // The immediate installer cancels the animator. The last pageflip
        // record remains authoritative until the interaction frame replaces it.
        self.restore_normal_root_window_with_transition(surface_id, Some(geometry))
    }

    fn restore_normal_root_window_with_transition(
        &mut self,
        surface_id: u32,
        interaction_geometry: Option<WindowGeometry>,
    ) -> bool {
        if let Some(window_id) = self.window_id_for_surface(surface_id) {
            self.leave_fullscreen_workspace(window_id);
        }
        let tiled_location = self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .and_then(|window| window.management)
            .filter(|management| management.layout() == LayoutMembership::Tiled)
            .map(|management| management.location());
        let previous_mode = self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .map(|window| window.state.mode())
            .unwrap_or(ToplevelMode::Normal);
        let presentation = self.mode_transition_presentation(surface_id);
        let window_open_was_active = self.window_open_presentation_active(surface_id);
        let source_geometry = self
            .current_visual_root_window_geometry(surface_id)
            .or_else(|| self.current_root_window_geometry(surface_id))
            .unwrap_or_else(|| WindowGeometry::new(self.surface_placement(surface_id), 0, 0));
        self.clear_resize_state_for_surfaces_with_reason(
            &[surface_id],
            WindowInteractionEndReason::ModeTransition,
        );
        if let Some(location) = tiled_location {
            self.cancel_tiled_resize_for_location(
                location,
                WindowInteractionEndReason::ModeTransition,
            );
        }
        self.clear_fullscreen_presentation_owner(surface_id);
        let window_id = self.window_id_for_surface(surface_id);
        let stored_restore_target = {
            let Some(window) = self.toplevel_window_state(surface_id) else {
                return false;
            };
            window.normal_restore_target()
        };
        if let Some(location) = tiled_location {
            let Some(window) = self.toplevel_window_state_mut(surface_id) else {
                return false;
            };
            window.set_mode(ToplevelMode::Normal);
            if let Some(window_id) = window_id {
                self.mark_astrea_toplevel_dirty(window_id);
            }
            let reflowed = self.reflow_tiled_location(location);
            if reflowed && let Some(window) = self.toplevel_window_state_mut(surface_id) {
                let _ = window.take_restore_geometry();
            }
            return reflowed;
        }
        let restore_target =
            interaction_geometry
                .map(NormalRestoreTarget::from_geometry)
                .or(stored_restore_target)
                .or_else(|| {
                    (previous_mode == ToplevelMode::Normal).then(|| {
                        NormalRestoreTarget::from_geometry(self.observed_normal_restore_geometry(
                            surface_id,
                            source_geometry.placement,
                        ))
                    })
                })
                .unwrap_or(NormalRestoreTarget::UnknownSize {
                    placement: source_geometry.placement,
                });
        match restore_target {
            NormalRestoreTarget::Known(restore_geometry) => {
                let Some(window) = self.toplevel_window_state_mut(surface_id) else {
                    return false;
                };
                window.set_mode(ToplevelMode::Normal);
                if let Some(window_id) = window_id {
                    self.mark_astrea_toplevel_dirty(window_id);
                }
                let configure_serial = self.send_configure_root_window_to(
                    surface_id,
                    ToplevelConfigureSize::Suggested {
                        width: restore_geometry.width,
                        height: restore_geometry.height,
                    },
                    &[],
                );
                let configured = configure_serial.is_some();
                self.set_surface_placement_with_cause(
                    surface_id,
                    restore_geometry.placement,
                    RenderGenerationCause::WindowMode,
                );
                let transition = if interaction_geometry.is_some() {
                    VisualGeometryTransition::Immediate
                } else {
                    mode_visual_transition(
                        presentation,
                        previous_mode,
                        ToplevelMode::Normal,
                        source_geometry,
                    )
                };
                self.install_xdg_mode_transition_visual_geometry(
                    surface_id,
                    restore_geometry,
                    transition,
                    configure_serial,
                );
                if interaction_geometry.is_none() {
                    self.retarget_window_open_after_mode_transition(
                        surface_id,
                        presentation,
                        window_open_was_active,
                    );
                }
                if configured && let Some(window) = self.toplevel_window_state_mut(surface_id) {
                    let _ = window.take_normal_restore_target();
                }
                configured
            }
            NormalRestoreTarget::UnknownSize { placement } => {
                let Some(window_id) = window_id else {
                    return false;
                };
                self.begin_pending_normal_restore(
                    surface_id,
                    window_id,
                    placement,
                    PendingNormalRestorePolicy::StoredPlacement,
                    source_geometry,
                )
            }
        }
    }

    pub(in crate::compositor) fn focused_root_surface_id(&self) -> Option<u32> {
        if let Some(window_id) = self.focused_window_id
            && let Some(window) = self.window(window_id)
        {
            return Some(window.root_surface_id);
        }
        self.focused_surface
            .as_ref()
            .map(|surface| self.root_surface_id_for_surface(compositor_surface_id(surface)))
    }

    pub(in crate::compositor) fn current_root_window_geometry(
        &self,
        surface_id: u32,
    ) -> Option<WindowGeometry> {
        if self.xdg_surface_lifecycles.contains_key(&surface_id) {
            let geometry = self.effective_xdg_window_geometry(surface_id)?.geometry;
            return Some(WindowGeometry::new(
                self.surface_placement(surface_id),
                u32::try_from(geometry.width).ok()?,
                u32::try_from(geometry.height).ok()?,
            ));
        }
        let surface = self
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == surface_id)
            .or_else(|| {
                self.toplevel_window_state(surface_id)?
                    .minimized_root_surface(surface_id)
            })?;
        Some(WindowGeometry::new(
            self.surface_placement(surface_id),
            surface.width,
            surface.height,
        ))
    }

    pub(in crate::compositor) fn current_visual_root_window_geometry(
        &self,
        surface_id: u32,
    ) -> Option<WindowGeometry> {
        if let Some(visual) = self.toplevel_visual_geometries.get(&surface_id) {
            return Some(visual.window_geometry());
        }
        if self.xdg_surface_lifecycles.contains_key(&surface_id) {
            let geometry = self.effective_xdg_window_geometry(surface_id)?.geometry;
            return Some(WindowGeometry::new(
                self.surface_placement(surface_id),
                u32::try_from(geometry.width).ok()?,
                u32::try_from(geometry.height).ok()?,
            ));
        }
        if let Some(window) = self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .filter(|window| {
                window.kind == DesktopWindowKind::Managed
                    && window.is_normal_x11_role()
                    && matches!(window.backend, WindowBackend::X11(_))
            })
            && let Some(geometry) = window.x11_geometry
        {
            return Some(geometry.frame);
        }
        let surface = self
            .renderable_surfaces
            .iter()
            .find(|surface| surface.surface_id == surface_id)
            .or_else(|| {
                self.toplevel_window_state(surface_id)?
                    .minimized_root_surface(surface_id)
            })?;
        Some(WindowGeometry::new(
            surface.placement,
            surface.width,
            surface.height,
        ))
    }

    pub(in crate::compositor) fn xdg_window_geometry_size(
        &self,
        surface_id: u32,
    ) -> Option<(u32, u32)> {
        let geometry = self.effective_xdg_window_geometry(surface_id)?.geometry;
        Some((
            u32::try_from(geometry.width).ok()?,
            u32::try_from(geometry.height).ok()?,
        ))
    }

    fn observed_normal_restore_geometry(
        &self,
        surface_id: u32,
        placement: SurfacePlacement,
    ) -> WindowGeometry {
        let Some(observation) = self.normal_restore_geometry_observation(surface_id) else {
            return WindowGeometry::new(placement, 0, 0);
        };
        let Ok(width) = u32::try_from(observation.geometry.width) else {
            return WindowGeometry::new(placement, 0, 0);
        };
        let Ok(height) = u32::try_from(observation.geometry.height) else {
            return WindowGeometry::new(placement, 0, 0);
        };
        WindowGeometry::new(placement, width, height)
    }

    pub(in crate::compositor) fn normal_restore_geometry_observation(
        &self,
        root_surface_id: u32,
    ) -> Option<NormalRestoreGeometryObservation> {
        self.effective_xdg_window_geometry(root_surface_id)
            .map(|effective| NormalRestoreGeometryObservation {
                geometry: effective.geometry,
                source: match effective.source {
                    EffectiveXdgWindowGeometrySource::ExplicitEffective => {
                        NormalRestoreGeometrySource::ExplicitPersistent
                    }
                    EffectiveXdgWindowGeometrySource::ImplicitSurfaceTree => {
                        NormalRestoreGeometrySource::ImplicitSurfaceTree
                    }
                },
            })
    }

    /// The focused window went away with `removed_surface_ids`. A child
    /// returns focus to the window it belongs to; anything else falls back to
    /// the topmost window.
    pub(in crate::compositor) fn focus_after_surfaces_removed(
        &mut self,
        removed_surface_ids: &[u32],
    ) {
        let parent_root = removed_surface_ids.iter().find_map(|surface_id| {
            let window = self.window(self.window_id_for_surface(*surface_id)?)?;
            let parent_root = self.window(window.relationships.parent?)?.root_surface_id;
            (!removed_surface_ids.contains(&parent_root)
                && self
                    .renderable_surfaces
                    .iter()
                    .any(|surface| surface.surface_id == parent_root))
            .then_some(parent_root)
        });
        if let Some(surface) = parent_root.and_then(|root| self.surface_resource_by_id(root)) {
            self.focus_surface(surface);
            return;
        }
        let _ = self.focus_topmost_renderable_toplevel();
    }

    pub(in crate::compositor) fn focus_topmost_renderable_toplevel(&mut self) -> bool {
        let Some(window_id) = self.topmost_renderable_toplevel_window_id() else {
            self.xdg_activation_sync_pending = true;
            return false;
        };
        let Some(surface) = self
            .window(window_id)
            .filter(|window| {
                self.renderable_surfaces
                    .iter()
                    .any(|surface| surface.surface_id == window.root_surface_id)
            })
            .and_then(|window| self.surface_resource_by_id(window.root_surface_id))
        else {
            self.xdg_activation_sync_pending = true;
            return false;
        };
        self.focus_surface(surface);
        true
    }

    pub(in crate::compositor) fn topmost_renderable_toplevel_window_id(&self) -> Option<WindowId> {
        let special_visible = self.workspace_manager.visible_special_workspace().is_some();
        let active_workspace = self.active_workspace();
        let candidates = self
            .window_stacking
            .iter()
            .enumerate()
            .filter_map(|(stack_index, window_id)| {
                let window = self.window(*window_id)?;
                if !window.is_workspace_managed()
                    || !self.window_is_visible_in_active_scene(*window_id)
                {
                    return None;
                }
                // Other outputs' workspaces are visible too, but keyboard focus
                // stays on the focused output.
                if window
                    .management
                    .and_then(|management| management.regular_workspace())
                    .is_some_and(|workspace| workspace != active_workspace)
                {
                    return None;
                }
                Some((
                    stack_index,
                    *window_id,
                    window.last_focus_serial,
                    window
                        .management
                        .is_some_and(|management| management.special_workspace().is_some()),
                ))
            })
            .collect::<Vec<_>>();
        let prefer_special = special_visible && candidates.iter().any(|candidate| candidate.3);
        candidates
            .into_iter()
            .filter(|candidate| !prefer_special || candidate.3)
            .max_by_key(|(stack_index, _, focus_serial, _)| (*focus_serial, *stack_index))
            .map(|(_, window_id, _, _)| window_id)
    }

    pub(in crate::compositor) fn raise_root_window(&mut self, surface_id: u32) -> bool {
        if self
            .window_id_for_surface(surface_id)
            .and_then(|window_id| self.window(window_id))
            .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
        {
            return self.raise_x11_family_for_surface(surface_id);
        }
        if let Some(window_id) = self.window_id_for_surface(surface_id) {
            let _ = self.raise_window_id(window_id);
        }
        let scene_effect = self.surface_is_visible_in_active_scene(surface_id);
        let mut raised_surfaces = Vec::new();
        let mut lower_surfaces = Vec::with_capacity(self.renderable_surfaces.len());
        for surface in self.renderable_surfaces.drain(..) {
            if self.surface_topology.root_surface_id(surface.surface_id) == surface_id {
                raised_surfaces.push(surface);
            } else {
                lower_surfaces.push(surface);
            }
        }
        if raised_surfaces.is_empty() {
            self.renderable_surfaces = lower_surfaces;
            self.rebuild_renderable_surface_index();
            return false;
        }
        lower_surfaces.extend(raised_surfaces);
        self.renderable_surfaces = lower_surfaces;
        self.rebuild_renderable_surface_index();
        self.refresh_active_scene_surface_order();
        self.advance_render_generation_with_scene_effect(
            RenderGenerationCause::WindowStack,
            scene_effect,
        );
        true
    }

    pub(in crate::compositor) fn resize_root_window_to(
        &mut self,
        surface_id: u32,
        width: u32,
        height: u32,
    ) -> bool {
        self.send_resize_root_window_to(surface_id, width, height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum ModeTransitionPresentation {
    Unpresented,
    Presented,
}

pub(in crate::compositor) fn mode_visual_transition(
    presentation: ModeTransitionPresentation,
    previous: ToplevelMode,
    target: ToplevelMode,
    source_geometry: WindowGeometry,
) -> VisualGeometryTransition {
    match presentation {
        ModeTransitionPresentation::Unpresented => VisualGeometryTransition::Immediate,
        ModeTransitionPresentation::Presented => mode_transition_animation_kind(previous, target)
            .map_or(VisualGeometryTransition::Immediate, |kind| {
                VisualGeometryTransition::Animated {
                    source: source_geometry,
                    kind,
                }
            }),
    }
}

pub(in crate::compositor) fn mode_transition_animation_kind(
    previous: ToplevelMode,
    target: ToplevelMode,
) -> Option<PresentationAnimationKind> {
    match (previous, target) {
        (previous, ToplevelMode::Fullscreen) if previous != ToplevelMode::Fullscreen => {
            Some(PresentationAnimationKind::FullscreenEnter)
        }
        (ToplevelMode::Fullscreen, target) if target != ToplevelMode::Fullscreen => {
            Some(PresentationAnimationKind::FullscreenExit)
        }
        (previous, ToplevelMode::Maximized) if previous != ToplevelMode::Maximized => {
            Some(PresentationAnimationKind::MaximizeEnter)
        }
        (ToplevelMode::Maximized, target) if target != ToplevelMode::Maximized => {
            Some(PresentationAnimationKind::MaximizeExit)
        }
        _ => None,
    }
}

fn popup_debug_log(message: impl FnOnce() -> String) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ENABLED.get_or_init(|| std::env::var_os("OBLIVION_ONE_POPUP_DEBUG").is_some()) {
        eprintln!("oblivion-one popup: {}", message());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_renderable_surface(surface_id: u32, width: u32, height: u32) -> RenderableSurface {
        let identity = BufferIdAllocator::default()
            .allocate()
            .expect("test buffer identity");
        RenderableSurface {
            alpha_multiplier: u32::MAX,
            surface_id,
            x: 0,
            y: 0,
            width,
            height,
            placement: SurfacePlacement::root(),
            render_backend: SurfaceRenderBackend::NativeWayland,
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: 1,
            commit_sequence: SurfaceCommitSequence::initial(),
            buffer: crate::render_backend::buffer::CommittedSurfaceBuffer::shm_snapshot(
                identity,
                BufferSize::new(width, height).expect("test size"),
                vec![0; width as usize * height as usize],
            ),
            viewport_source: None,
            viewport_destination: None,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            damage: RenderableSurfaceDamage::Full,
        }
    }

    #[test]
    fn mode_transition_animation_kind_keeps_maximize_and_fullscreen_distinct() {
        assert_eq!(
            mode_transition_animation_kind(ToplevelMode::Normal, ToplevelMode::Maximized),
            Some(PresentationAnimationKind::MaximizeEnter)
        );
        assert_eq!(
            mode_transition_animation_kind(ToplevelMode::Maximized, ToplevelMode::Normal),
            Some(PresentationAnimationKind::MaximizeExit)
        );
        assert_eq!(
            mode_transition_animation_kind(ToplevelMode::Normal, ToplevelMode::Fullscreen),
            Some(PresentationAnimationKind::FullscreenEnter)
        );
        assert_eq!(
            mode_transition_animation_kind(ToplevelMode::Fullscreen, ToplevelMode::Normal),
            Some(PresentationAnimationKind::FullscreenExit)
        );
    }

    #[test]
    fn never_explicit_window_geometry_observes_committed_root_logical_size_dynamically() {
        let root_surface_id = 10;
        let mut state = CompositorState::default();
        state.append_renderable_surface(test_renderable_surface(root_surface_id, 800, 600));

        let first = state.observed_normal_restore_geometry(
            root_surface_id,
            SurfacePlacement::absolute_root_at(40, 50),
        );
        assert_eq!((first.width, first.height), (800, 600));
        assert_eq!(
            state.normal_restore_geometry_observation(root_surface_id),
            Some(NormalRestoreGeometryObservation {
                geometry: XdgWindowGeometry::new(0, 0, 800, 600),
                source: NormalRestoreGeometrySource::ImplicitSurfaceTree,
            })
        );
        assert_eq!(
            state.committed_explicit_effective_xdg_geometry(root_surface_id),
            None
        );

        let root = state
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
            .expect("root renderable surface");
        root.width = 1024;
        root.height = 768;
        let second = state.observed_normal_restore_geometry(
            root_surface_id,
            SurfacePlacement::absolute_root_at(40, 50),
        );

        assert_eq!((second.width, second.height), (1024, 768));
        assert_eq!(
            state.normal_restore_geometry_observation(root_surface_id),
            Some(NormalRestoreGeometryObservation {
                geometry: XdgWindowGeometry::new(0, 0, 1024, 768),
                source: NormalRestoreGeometrySource::ImplicitSurfaceTree,
            })
        );
        assert_eq!(
            state.committed_explicit_effective_xdg_geometry(root_surface_id),
            None
        );
    }

    #[test]
    fn explicit_geometry_stays_authoritative_when_committed_content_changes() {
        let root_surface_id = 11;
        let explicit = XdgWindowGeometry::new(10, 10, 520, 410);
        let mut state = CompositorState::default();
        state.append_renderable_surface(test_renderable_surface(root_surface_id, 600, 500));
        state.set_test_effective_xdg_window_geometry(root_surface_id, explicit);

        let root = state
            .renderable_surfaces
            .iter_mut()
            .find(|surface| surface.surface_id == root_surface_id)
            .expect("root renderable surface");
        root.width = 900;
        root.height = 700;

        let observed = state.observed_normal_restore_geometry(
            root_surface_id,
            SurfacePlacement::absolute_root_at(40, 50),
        );
        assert_eq!((observed.width, observed.height), (520, 410));
        assert_eq!(
            state.normal_restore_geometry_observation(root_surface_id),
            Some(NormalRestoreGeometryObservation {
                geometry: explicit,
                source: NormalRestoreGeometrySource::ExplicitPersistent,
            })
        );
        assert_eq!(
            state.committed_explicit_effective_xdg_geometry(root_surface_id),
            Some(explicit)
        );
    }

    #[test]
    fn implicit_geometry_includes_live_subsurface_bounds_but_excludes_popups() {
        let root_surface_id = 12;
        let subsurface_id = 13;
        let popup_id = 14;
        let mut state = CompositorState::default();
        state.append_renderable_surface(test_renderable_surface(root_surface_id, 400, 300));
        state.append_renderable_surface(test_renderable_surface(subsurface_id, 200, 150));
        state.append_renderable_surface(test_renderable_surface(popup_id, 500, 500));
        state.store_surface_placement(
            subsurface_id,
            SurfacePlacement::subsurface(root_surface_id, 350, -20),
        );
        state.store_surface_placement(
            popup_id,
            SurfacePlacement::subsurface(root_surface_id, 900, 0),
        );
        state.surface_role_lifecycles.insert(
            subsurface_id,
            super::super::roles::SurfaceRoleLifecycle {
                permanent: Some(super::super::roles::PermanentSurfaceRole::Subsurface),
                live_instance: Some(super::super::roles::LiveRoleInstance::Subsurface {
                    parent_id: root_surface_id,
                }),
                xdg_association: false,
            },
        );
        state.surface_role_lifecycles.insert(
            popup_id,
            super::super::roles::SurfaceRoleLifecycle {
                permanent: Some(super::super::roles::PermanentSurfaceRole::XdgPopup),
                live_instance: Some(super::super::roles::LiveRoleInstance::XdgPopup),
                xdg_association: true,
            },
        );

        let observed = state.observed_normal_restore_geometry(
            root_surface_id,
            SurfacePlacement::absolute_root_at(40, 50),
        );
        assert_eq!((observed.width, observed.height), (550, 320));
        assert_eq!(
            state.normal_restore_geometry_observation(root_surface_id),
            Some(NormalRestoreGeometryObservation {
                geometry: XdgWindowGeometry::new(0, -20, 550, 320),
                source: NormalRestoreGeometrySource::ImplicitSurfaceTree,
            })
        );
        assert_eq!(
            state.committed_explicit_effective_xdg_geometry(root_surface_id),
            None
        );
    }

    #[test]
    fn current_root_window_geometry_uses_complete_implicit_tree_bounds() {
        let root_surface_id = 16;
        let child_surface_id = 17;
        let mut state = CompositorState::default();
        state.append_renderable_surface(test_renderable_surface(root_surface_id, 400, 300));
        state
            .xdg_surface_lifecycles
            .insert(root_surface_id, XdgSurfaceLifecycle::default());
        state.append_renderable_surface(test_renderable_surface(child_surface_id, 200, 100));
        state.store_surface_placement(
            child_surface_id,
            SurfacePlacement::subsurface(root_surface_id, -20, -10),
        );
        state.surface_role_lifecycles.insert(
            child_surface_id,
            super::super::roles::SurfaceRoleLifecycle {
                permanent: Some(super::super::roles::PermanentSurfaceRole::Subsurface),
                live_instance: Some(super::super::roles::LiveRoleInstance::Subsurface {
                    parent_id: root_surface_id,
                }),
                xdg_association: false,
            },
        );

        let geometry = state
            .current_root_window_geometry(root_surface_id)
            .expect("mapped root geometry");

        assert_eq!((geometry.width, geometry.height), (420, 310));
    }

    #[test]
    fn normal_mapped_implicit_content_is_known_before_maximize_but_empty_content_is_unknown() {
        let root_surface_id = 15;
        let placement = SurfacePlacement::absolute_root_at(40, 50);
        let mut state = CompositorState::default();
        state.append_renderable_surface(test_renderable_surface(root_surface_id, 800, 600));
        let mut normal = WindowState::default();
        normal.capture_restore_geometry(
            state.observed_normal_restore_geometry(root_surface_id, placement),
        );
        normal.set_mode(ToplevelMode::Maximized);
        assert_eq!(
            normal.normal_restore_target(),
            Some(NormalRestoreTarget::Known(WindowGeometry::new(
                placement, 800, 600,
            )))
        );

        let empty = CompositorState::default();
        let mut unknown = WindowState::default();
        unknown.capture_restore_geometry(
            empty.observed_normal_restore_geometry(root_surface_id, placement),
        );
        unknown.set_mode(ToplevelMode::Maximized);
        assert_eq!(
            unknown.normal_restore_target(),
            Some(NormalRestoreTarget::UnknownSize { placement })
        );
    }

    #[test]
    fn xwayland_restore_wait_diagnostics_distinguish_placement_and_deduplicate() {
        let cascaded = SurfacePlacement::root_at(17, -11);
        let parent_relative = SurfacePlacement::subsurface(91, 5, 7);
        assert!(
            lifecycle_placement_diagnostic_fields("canonical", Some(cascaded))
                .contains("canonical_root_mode=cascaded_window")
        );
        assert!(
            lifecycle_placement_diagnostic_fields("canonical", Some(cascaded))
                .contains("canonical_local_x=17 canonical_local_y=-11")
        );
        assert!(
            lifecycle_placement_diagnostic_fields("source", Some(parent_relative))
                .contains("source_parent_surface_id=91")
        );
        assert!(
            lifecycle_placement_diagnostic_fields("source", Some(parent_relative))
                .contains("source_root_mode=cascaded_window")
        );

        let canonical_geometry = Some(WindowGeometry::new(cascaded, 800, 600));
        let expected = Some(PresentationRect::new(137.0, 91.0, 800.0, 600.0).unwrap());
        let first_wait = PendingXwaylandRestoreWait::new(
            PendingXwaylandRestoreWaitReason::GeometryMismatch,
            Some(25),
            canonical_geometry,
            expected,
            None,
        );
        let mut last_fingerprint = None;
        let mut suppressed_count = 0;
        let mut emitted = 0;
        for _ in 0..100 {
            if record_pending_xwayland_restore_wait(
                &mut last_fingerprint,
                &mut suppressed_count,
                pending_xwayland_restore_wait_fingerprint(first_wait),
            )
            .is_some()
            {
                emitted += 1;
            }
        }
        assert_eq!(emitted, 1);

        let changed_wait = PendingXwaylandRestoreWait::new(
            PendingXwaylandRestoreWaitReason::GeometryMismatch,
            Some(25),
            canonical_geometry,
            Some(PresentationRect::new(137.0, 91.0, 1024.0, 768.0).unwrap()),
            None,
        );
        assert_eq!(
            record_pending_xwayland_restore_wait(
                &mut last_fingerprint,
                &mut suppressed_count,
                pending_xwayland_restore_wait_fingerprint(changed_wait),
            ),
            Some(99),
            "a changed geometry emits once and reports the suppressed repeats"
        );
    }

    #[test]
    fn restore_geometry_materialization_accepts_cascaded_and_rejects_parent_relative_frames() {
        let expected = PresentationRect::new(137.0, 91.0, 800.0, 600.0).unwrap();
        let cascaded = WindowGeometry::new(SurfacePlacement::root_at(17, -11), 800, 600);
        assert_eq!(
            pending_xwayland_restore_canonical_rect(cascaded, Some(expected)),
            Ok(expected),
            "CascadedWindow local coordinates are accepted only alongside a materialized rectangle"
        );
        let absolute = WindowGeometry::new(SurfacePlacement::absolute_root_at(900, 700), 800, 600);
        assert_eq!(
            pending_xwayland_restore_canonical_rect(absolute, Some(expected)),
            Ok(expected),
            "the materialized output rectangle is independent of raw placement representation"
        );

        let parent_relative = WindowGeometry::new(SurfacePlacement::subsurface(91, 5, 7), 800, 600);
        assert_eq!(
            pending_xwayland_restore_canonical_rect(parent_relative, Some(expected)),
            Err(PendingXwaylandRestoreWaitReason::ParentRelativeCanonicalGeometry),
            "a parent-relative frame cannot be normalized as a managed top-level"
        );
    }
}
