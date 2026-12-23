use crate::wm::{
    LayoutMembership, SpecialWorkspaceId, SpecialWorkspaceToggleOutcome, WorkspaceId,
    WorkspaceLocation, WorkspaceSwitchOutcome,
};
use crate::{
    animation_control::{AnimationEffect, AnimationRuntimeCapabilities, AnimationSlot},
    presentation_animation::AnimationTime,
};

use super::pointer_constraints::PointerConstraintDeactivationReason;
use super::workspace_presentation::workspace_slide_curve;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowWorkspaceChange {
    window_id: WindowId,
    previous: WorkspaceLocation,
    new: WorkspaceLocation,
}

/// How long a launch-on-empty spawn blocks repeat spawns for the same special
/// while its first window has not mapped yet.
const SPECIAL_WORKSPACE_LAUNCH_PENDING_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

#[derive(Debug, Default)]
struct WorkspaceMembershipTransition {
    changes: Vec<WindowWorkspaceChange>,
    active_scene_changed: bool,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::compositor) struct FullscreenWorkspace {
    pub(super) origin: WorkspaceId,
    pub(super) dedicated: WorkspaceId,
    borrowed_from: Option<OutputId>,
}

impl CompositorState {
    pub(super) fn enter_fullscreen_workspace(&mut self, window_id: WindowId) {
        if !self.animation_control.configuration().fullscreen_workspace
            || self.fullscreen_workspaces.contains_key(&window_id)
            || self.workspace_family_root(window_id) != window_id
        {
            return;
        }
        let Some(origin) = self
            .window(window_id)
            .and_then(|window| window.management)
            .and_then(|management| management.regular_workspace())
        else {
            return;
        };
        if self.fullscreen_workspace_origin(origin).is_some()
            || !self.workspace_has_other_windows(origin, window_id)
        {
            return;
        }
        let output = self.workspace_manager.workspace_output(origin);
        let dedicated = self.open_workspace_after(origin).or_else(|| {
            let occupied = self.occupied_workspaces();
            self.workspace_manager
                .workspaces()
                .filter(|&workspace| {
                    workspace != origin && self.workspace_is_free(workspace, &occupied)
                })
                .min_by_key(|&workspace| {
                    (
                        self.workspace_manager.workspace_output(workspace) != output,
                        workspace < origin,
                        workspace,
                    )
                })
        });
        let Some(dedicated) = dedicated else {
            return;
        };
        let borrowed_from = self
            .workspace_manager
            .workspace_output(dedicated)
            .filter(|&owner| Some(owner) != output);
        if let Some(output) = output.filter(|_| borrowed_from.is_some())
            && !self
                .workspace_manager
                .assign_hidden_workspace(dedicated, output)
        {
            return;
        }
        if !self.move_window_family_to_workspace(window_id, dedicated) {
            if let Some(owner) = borrowed_from {
                self.workspace_manager
                    .assign_hidden_workspace(dedicated, owner);
            }
            return;
        }
        self.fullscreen_workspaces.insert(
            window_id,
            FullscreenWorkspace {
                origin,
                dedicated,
                borrowed_from,
            },
        );
        if self.workspace_manager.is_visible(origin) {
            let roots = self.fullscreen_transition_family_roots(window_id);
            self.activate_fullscreen_workspace(dedicated, roots);
        }
    }

    /// On destruction the owner is already gone, but its dialogs may survive.
    pub(super) fn leave_fullscreen_workspace(&mut self, window_id: WindowId) {
        let Some(space) = self.fullscreen_workspaces.remove(&window_id) else {
            return;
        };
        let desired = self
            .desktop_windows
            .iter()
            .filter(|(_, window)| {
                window
                    .management
                    .and_then(|state| state.regular_workspace())
                    == Some(space.dedicated)
            })
            .map(|(&id, _)| (id, WorkspaceLocation::Regular(space.origin)))
            .collect::<HashMap<_, _>>();
        // Carry the live family across the slide; other windows move back
        // to the desktop normally. A destroyed owner cannot be carried.
        let roots = self.fullscreen_transition_family_roots(window_id);
        if !desired.is_empty() && !self.move_windows_to_locations(&desired) {
            if self.window(window_id).is_some() {
                self.fullscreen_workspaces.insert(window_id, space);
            }
            return;
        }
        if self.workspace_manager.is_visible(space.dedicated) {
            self.raise_window_id(window_id);
            self.activate_fullscreen_workspace(space.origin, roots);
            // The closing Space's number may immediately be reused by the
            // following desktop. Never paint that unrelated desktop in the
            // outgoing cell of this transition.
            self.workspace_presentation
                .suppress_departing_cell(space.dedicated);
        } else {
            self.note_workspace_left(space.dedicated);
        }
        if let Some(output) = space.borrowed_from {
            self.workspace_manager
                .assign_hidden_workspace(space.dedicated, output);
        } else {
            self.close_workspace_gap(space.dedicated);
        }
        self.publish_workspace_state();
    }

    /// Moves a fullscreen window out of its Space onto `target`, still
    /// fullscreen there; the Space closes and the view follows the window.
    fn move_fullscreen_space_to_workspace(&mut self, root: WindowId, target: WorkspaceId) -> bool {
        let Some(space) = self.fullscreen_workspaces.get(&root).copied() else {
            return false;
        };
        if target == space.dedicated
            || !self.workspace_manager.contains(target)
            || self.fullscreen_workspace_origin(target).is_some()
        {
            return false;
        }
        self.fullscreen_workspaces.remove(&root);
        // Windows opened inside the Space go along with it.
        let desired = self
            .desktop_windows
            .iter()
            .filter(|(_, window)| {
                window
                    .management
                    .and_then(|state| state.regular_workspace())
                    == Some(space.dedicated)
            })
            .map(|(&id, _)| (id, WorkspaceLocation::Regular(target)))
            .collect::<HashMap<_, _>>();
        if !self.move_windows_to_locations(&desired) {
            self.fullscreen_workspaces.insert(root, space);
            return false;
        }
        if self.workspace_manager.is_visible(space.dedicated) {
            let _ = self.raise_window_id(root);
            let _ = self.activate_workspace(target);
        } else {
            self.note_workspace_left(space.dedicated);
        }
        if let Some(output) = space.borrowed_from {
            self.workspace_manager
                .assign_hidden_workspace(space.dedicated, output);
        } else {
            self.close_workspace_gap(space.dedicated);
        }
        self.publish_workspace_state();
        true
    }

    /// A window alone on its desktop goes fullscreen in place: a Space only
    /// opens when other, unminimized windows would stay behind it.
    fn workspace_has_other_windows(&self, workspace: WorkspaceId, root: WindowId) -> bool {
        self.desktop_windows.iter().any(|(&id, window)| {
            window
                .management
                .and_then(|state| state.regular_workspace())
                == Some(workspace)
                && !window.state.is_minimized()
                && self.workspace_family_root(id) != root
        })
    }

    fn occupied_workspaces(&self) -> HashSet<WorkspaceId> {
        self.desktop_windows
            .values()
            .filter_map(|window| window.management?.regular_workspace())
            .collect()
    }

    /// Hidden, empty and not held by the Spaces bar or a fullscreen window.
    fn workspace_is_free(&self, workspace: WorkspaceId, occupied: &HashSet<WorkspaceId>) -> bool {
        !self.workspace_manager.is_visible(workspace)
            && !occupied.contains(&workspace)
            && !self.workspace_is_kept(workspace)
            && self.fullscreen_workspace_origin(workspace).is_none()
    }

    /// The desktops of `origin`'s output that follow it, up to the first one
    /// that is free or belongs to another output.
    fn workspace_run_after(
        &self,
        origin: WorkspaceId,
        occupied: &HashSet<WorkspaceId>,
    ) -> (Vec<WorkspaceId>, Option<WorkspaceId>) {
        let output = self.workspace_manager.workspace_output(origin);
        let mut following = self
            .workspace_manager
            .workspaces()
            .filter(|&workspace| workspace > origin)
            .collect::<Vec<_>>();
        following.sort_unstable();
        let mut run = Vec::new();
        for workspace in following {
            if self.workspace_manager.workspace_output(workspace) != output {
                return (run, None);
            }
            if self.workspace_is_free(workspace, occupied) {
                return (run, Some(workspace));
            }
            run.push(workspace);
        }
        (run, None)
    }

    /// macOS opens a fullscreen Space right after the desktop it came from:
    /// the desktops after `origin` move up by one to the next free number and
    /// the one after `origin` is returned, free.
    fn open_workspace_after(&mut self, origin: WorkspaceId) -> Option<WorkspaceId> {
        let occupied = self.occupied_workspaces();
        let (run, free) = self.workspace_run_after(origin, &occupied);
        let free = free?;
        // Only the shown desktop can follow its contents to a new number.
        if run
            .iter()
            .any(|&workspace| self.workspace_manager.is_visible(workspace))
        {
            return None;
        }
        let chain = run.iter().copied().chain([free]).collect::<Vec<_>>();
        let destination = chain
            .iter()
            .zip(&chain[1..])
            .map(|(&source, &target)| (source, target))
            .collect::<HashMap<_, _>>();
        self.relocate_workspace_contents(&destination);
        Some(chain[0])
    }

    /// The Space closes like on macOS: the desktops after `dedicated` move
    /// back down by one, so they keep the numbers they had before it opened.
    fn close_workspace_gap(&mut self, dedicated: WorkspaceId) {
        let occupied = self.occupied_workspaces();
        if !self.workspace_is_free(dedicated, &occupied) {
            return;
        }
        let (run, _) = self.workspace_run_after(dedicated, &occupied);
        let active = self.active_workspace();
        let visible_elsewhere = |workspace: &WorkspaceId| {
            *workspace != active && self.workspace_manager.is_visible(*workspace)
        };
        if run.is_empty() || run.iter().any(visible_elsewhere) {
            return;
        }
        let chain = [dedicated].into_iter().chain(run).collect::<Vec<_>>();
        let destination = chain[1..]
            .iter()
            .zip(&chain)
            .map(|(&source, &target)| (source, target))
            .collect::<HashMap<_, _>>();
        self.relocate_workspace_contents(&destination);
    }

    fn fullscreen_transition_family_roots(&self, window_id: WindowId) -> Vec<u32> {
        self.desktop_windows
            .keys()
            .copied()
            .filter(|candidate| self.window_is_in_family(*candidate, window_id))
            .filter_map(|member| self.window(member).map(|window| window.root_surface_id))
            .collect()
    }

    fn activate_fullscreen_workspace(&mut self, workspace: WorkspaceId, roots: Vec<u32>) {
        self.close_workspace_overview();
        if self.activate_workspace(workspace).is_changed() {
            // Use the same screen-space carry as a followed window move.
            // Its own geometry track expands/shrinks independently while
            // the old and new workspace cells slide underneath.
            self.workspace_presentation.carry(roots);
        }
    }

    pub(super) fn fullscreen_workspace_origin(
        &self,
        dedicated: WorkspaceId,
    ) -> Option<WorkspaceId> {
        self.fullscreen_workspaces
            .values()
            .find(|space| space.dedicated == dedicated)
            .map(|space| space.origin)
    }

    pub(in crate::compositor) fn active_workspace(&self) -> WorkspaceId {
        self.workspace_manager.active_workspace()
    }

    /// True when the workspace switch effect is a slide and animations are on.
    pub(in crate::compositor) fn workspace_slide_effect_enabled(&self) -> bool {
        self.animation_control.enabled()
            && matches!(
                self.workspace_switch_effect(),
                AnimationEffect::WorkspaceSlide | AnimationEffect::WorkspaceSlideVertical
            )
    }

    /// The moved window rides along with a following workspace switch.
    fn workspace_window_move_carries(&self) -> bool {
        self.animation_control.effective_effect(
            AnimationSlot::WorkspaceWindowMove,
            AnimationRuntimeCapabilities::default(),
        ) == AnimationEffect::WorkspaceCarry
    }

    fn workspace_switch_effect(&self) -> AnimationEffect {
        self.animation_control.effective_effect(
            AnimationSlot::WorkspaceSwitch,
            AnimationRuntimeCapabilities::default(),
        )
    }

    fn workspace_slide_admission_fallback(
        &self,
        previous: WorkspaceId,
        target: WorkspaceId,
    ) -> Option<&'static str> {
        if !self.workspace_slide_effect_enabled() {
            return Some("effect_disabled");
        }

        if self
            .workspace_manager
            .workspace_axis_position(previous)
            .is_none()
            || self
                .workspace_manager
                .workspace_axis_position(target)
                .is_none()
        {
            return Some("invalid_workspace_axis");
        }
        // The slide moves the whole scene; with several outputs it would drag
        // the other outputs' workspaces along.
        if self.workspace_manager.outputs().nth(1).is_some() {
            return Some("multi_output");
        }
        if self.lifecycle_animation_has_pending_visible() {
            return Some("retained_lifecycle_active");
        }
        // A held button, a window being moved or a drag in flight keeps the
        // slide: the switch ends the departing window's interaction before the
        // first slide frame, and the drag icon and cursor are not workspace
        // content, so they stay put while the workspaces move.
        None
    }

    fn begin_workspace_slide(
        &mut self,
        outcome: WorkspaceSwitchOutcome,
        sampled_at: AnimationTime,
    ) {
        let WorkspaceSwitchOutcome::Changed { previous, current } = outcome else {
            return;
        };
        if let Some(reason) = self.workspace_slide_admission_fallback(previous, current) {
            let transition_id = self
                .workspace_presentation
                .transition()
                .map_or(0, |transition| transition.id.get());
            self.workspace_presentation.clear();
            if crate::pointer_debug::cursor_responsiveness_trace_enabled() {
                eprintln!(
                    "workspace_slide_fallback transition_id={transition_id} reason={reason} previous_workspace={} target_workspace={}",
                    previous.get(),
                    current.get(),
                );
            }
            return;
        }

        let speed = self
            .animation_control
            .configuration()
            .speed_for(AnimationSlot::WorkspaceSwitch);
        let curve = workspace_slide_curve(speed);
        let retarget = self.workspace_presentation.transition().is_some();
        self.workspace_presentation.set_vertical(
            self.workspace_switch_effect() == AnimationEffect::WorkspaceSlideVertical,
        );
        if let Some(transition_id) = self.workspace_presentation.activate_for_switch(
            outcome,
            &self.workspace_manager,
            sampled_at,
            curve,
        ) && crate::pointer_debug::cursor_responsiveness_trace_enabled()
            && let Some(transition) = self.workspace_presentation.transition()
        {
            let event = if retarget {
                "workspace_slide_retarget"
            } else {
                "workspace_slide_start"
            };
            eprintln!(
                "{event} transition_id={} previous_workspace={} target_workspace={} start_position={:.6} start_velocity={:.6} target_position={:.6}",
                transition_id.get(),
                previous.get(),
                current.get(),
                transition.start_position,
                transition.start_velocity,
                transition.target_position,
            );
        }
    }

    pub(in crate::compositor) fn toggle_special_workspace(
        &mut self,
        id: SpecialWorkspaceId,
    ) -> SpecialWorkspaceToggleOutcome {
        let previous_selection = self.active_scene_selection();
        self.workspace_scene_transition_active = true;
        let outcome = self.workspace_manager.toggle_special_workspace(id);
        let sampled_at = AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0));
        self.begin_special_workspace_presentation(outcome, sampled_at);
        let new_selection = self.active_scene_selection();
        let shown_location = match outcome {
            SpecialWorkspaceToggleOutcome::Opened { id }
            | SpecialWorkspaceToggleOutcome::Switched { current: id, .. } => {
                Some(WorkspaceLocation::Special(id))
            }
            SpecialWorkspaceToggleOutcome::Closed { .. }
            | SpecialWorkspaceToggleOutcome::UnknownSpecial { .. } => None,
        };
        let layout_batch = shown_location.is_some_and(|location| {
            (self.tiled_layout.tree(location).is_some()
                && self.tiled_layout_dirty.contains(&location))
                || self.location_has_deferred_floating_restore(location)
        });
        if let Some(special_location) = shown_location.filter(|_| layout_batch) {
            self.begin_layout_reflow_batch();
            if self.tiled_layout_dirty.contains(&special_location) {
                let _ = self.reflow_tiled_location(special_location);
            }
            let _ = self.apply_deferred_floating_restores(special_location);
        }
        let departing_window_ids =
            self.departing_window_ids_for_scene_selection(previous_selection, new_selection);
        self.cancel_workspace_transition_state_for_window_ids(&departing_window_ids);
        let scene_update = self.rebuild_active_scene_view();
        self.deactivate_pointer_constraints_for_departing_window_ids(
            &departing_window_ids,
            PointerConstraintDeactivationReason::WorkspaceDeparture,
        );
        self.reconcile_idle_inhibition();
        self.mark_astrea_toplevel_structure_dirty();
        self.recompute_layer_keyboard_focus();
        if shown_location.is_some()
            && self.active_exclusive_layer_surface_id().is_none()
            && self
                .topmost_renderable_toplevel_window_id()
                .and_then(|window_id| self.window(window_id))
                .is_some_and(|window| {
                    window
                        .management
                        .is_some_and(|management| management.special_workspace().is_some())
                })
        {
            let _ = self.focus_topmost_renderable_toplevel();
        }
        if matches!(
            outcome,
            SpecialWorkspaceToggleOutcome::Closed { .. }
                | SpecialWorkspaceToggleOutcome::Switched { .. }
        ) && self
            .focused_window_id
            .is_some_and(|window_id| !self.window_is_visible_in_active_scene(window_id))
        {
            self.focused_window_id = None;
            if self.active_exclusive_layer_surface_id().is_none() {
                self.focused_surface = None;
                self.clear_keyboard_focus();
                let _ = self.focus_topmost_renderable_toplevel();
            } else {
                self.recompute_layer_keyboard_focus();
            }
        }
        self.workspace_scene_transition_active = false;
        self.reconcile_wayland_dnd_target_after_scene_transition();
        self.refresh_pointer_focus_at_last_position();
        if scene_update.visual_scene_changed {
            self.advance_render_generation(RenderGenerationCause::WorkspaceSwitch);
        }
        if layout_batch {
            let _ = self.finish_layout_reflow_batch();
        }
        outcome
    }

    fn location_is_visible_in_selection(
        location: WorkspaceLocation,
        selection: ActiveSceneSelection,
    ) -> bool {
        match location {
            WorkspaceLocation::Regular(workspace) => selection.regular.contains(workspace),
            WorkspaceLocation::Special(special) => selection.special == Some(special),
        }
    }

    fn departing_window_ids_for_scene_selection(
        &self,
        previous: ActiveSceneSelection,
        new: ActiveSceneSelection,
    ) -> Vec<WindowId> {
        self.desktop_windows
            .keys()
            .copied()
            .filter(|window_id| {
                let Some(owner_id) = self.workspace_owner_window_id(*window_id) else {
                    return false;
                };
                let Some(location) = self
                    .window(owner_id)
                    .and_then(|window| window.management)
                    .map(|management| management.location())
                else {
                    return false;
                };
                Self::location_is_visible_in_selection(location, previous)
                    && !Self::location_is_visible_in_selection(location, new)
            })
            .collect()
    }

    pub(in crate::compositor) fn active_scene_selection(&self) -> ActiveSceneSelection {
        ActiveSceneSelection {
            regular: self.workspace_manager.visible_workspaces(),
            special: self.workspace_manager.visible_special_workspace(),
        }
    }

    /// Location a newly managed toplevel joins: the visible special workspace
    /// while one is shown (new windows follow the focused workspace), otherwise
    /// the active regular workspace.
    pub(in crate::compositor) fn initial_window_location(&self) -> WorkspaceLocation {
        match self.workspace_manager.visible_special_workspace() {
            Some(special) => WorkspaceLocation::Special(special),
            // A window opened inside a dedicated fullscreen Space stays there,
            // visible above the fullscreen window, and returns to the origin
            // with it when fullscreen ends.
            None => WorkspaceLocation::Regular(self.active_workspace()),
        }
    }

    /// Short identity of an owner root for debug traces: the layer-shell
    /// namespace, or the window app id and workspace location.
    pub(in crate::compositor) fn debug_surface_identity(&self, root_surface_id: u32) -> String {
        if let Some(layer) = self.layer_surfaces.get(&root_surface_id) {
            return format!("layer:{}", layer.namespace);
        }
        match self
            .window_id_for_surface(root_surface_id)
            .and_then(|window_id| self.window(window_id))
        {
            Some(window) => format!(
                "win:{}:{:?}",
                window.metadata.app_id.as_deref().unwrap_or("?"),
                window.management.map(|management| management.location())
            ),
            None => "?".to_owned(),
        }
    }

    pub(in crate::compositor) fn special_workspace_is_shown(&self, id: SpecialWorkspaceId) -> bool {
        self.workspace_manager.visible_special_workspace() == Some(id)
    }

    pub(in crate::compositor) fn special_workspace_is_empty(&self, id: SpecialWorkspaceId) -> bool {
        let location = WorkspaceLocation::Special(id);
        !self.desktop_windows.values().any(|window| {
            window
                .management
                .is_some_and(|management| management.location() == location)
        })
    }

    /// Decides whether a launch-on-empty spawn for `id` should be issued now.
    /// Returns true only when the special is empty and no spawn is already
    /// pending for it; a true result records the pending launch at `now`.
    pub(in crate::compositor) fn claim_special_workspace_launch(
        &mut self,
        id: SpecialWorkspaceId,
        now: std::time::Instant,
    ) -> bool {
        if !self.special_workspace_is_empty(id) {
            return false;
        }
        if let Some(issued) = self.special_workspace_launch_pending.get(&id)
            && now.saturating_duration_since(*issued) < SPECIAL_WORKSPACE_LAUNCH_PENDING_TIMEOUT
        {
            return false;
        }
        self.special_workspace_launch_pending.insert(id, now);
        true
    }

    /// Clears a pending launch whose spawn did not produce a process.
    pub(in crate::compositor) fn release_special_workspace_launch(
        &mut self,
        id: SpecialWorkspaceId,
    ) {
        self.special_workspace_launch_pending.remove(&id);
    }

    /// A managed window mapping into a special workspace satisfies its pending launch.
    pub(in crate::compositor) fn clear_special_workspace_launch_pending_for_window(
        &mut self,
        window_id: WindowId,
    ) {
        let location = self
            .window(window_id)
            .and_then(|window| window.management)
            .map(|management| management.location());
        if let Some(WorkspaceLocation::Special(id)) = location {
            self.special_workspace_launch_pending.remove(&id);
        }
    }

    pub(in crate::compositor) fn scene_work_owner_for_window(
        &self,
        window_id: WindowId,
    ) -> SceneWorkOwner {
        let Some(owner_id) = self.workspace_owner_window_id(window_id) else {
            return SceneWorkOwner::Global;
        };
        self.window(owner_id)
            .and_then(|window| window.management)
            .map_or(SceneWorkOwner::Global, |management| {
                SceneWorkOwner::Location(management.location())
            })
    }

    pub(in crate::compositor) fn scene_work_owner_for_surface(
        &self,
        surface_id: u32,
    ) -> SceneWorkOwner {
        if let Some(workspace) = self.workspace_overview_live_preview_workspace(surface_id) {
            return SceneWorkOwner::Location(WorkspaceLocation::Regular(workspace));
        }
        let root_surface_id = self
            .popup_nodes
            .get(&surface_id)
            .map(|node| node.owner_root_id)
            .unwrap_or_else(|| self.root_surface_id_for_surface(surface_id));
        self.window_id_for_surface(root_surface_id)
            .map_or(SceneWorkOwner::Global, |window_id| {
                self.scene_work_owner_for_window(window_id)
            })
    }

    pub(in crate::compositor) fn window_is_visible_in_active_scene(
        &self,
        window_id: WindowId,
    ) -> bool {
        if self.session_lock.hides_content() {
            return false;
        }
        let Some(owner_id) = self.workspace_owner_window_id(window_id) else {
            // A surface with no managed application owner is output/global
            // work. Managed auxiliary surfaces resolve to their canonical
            // root before reaching this branch.
            return self
                .window(window_id)
                .is_some_and(|window| window.management.is_none());
        };
        let Some(window) = self.window(owner_id) else {
            return false;
        };
        let visible = window
            .management
            .is_some_and(|management| match management.location() {
                WorkspaceLocation::Regular(workspace) => {
                    self.active_scene_selection().regular.contains(workspace)
                }
                WorkspaceLocation::Special(special) => {
                    self.active_scene_selection().special == Some(special)
                }
            });
        visible && !window.state.is_minimized()
    }

    pub(in crate::compositor) fn surface_is_visible_in_active_scene(
        &self,
        surface_id: u32,
    ) -> bool {
        let root_surface_id = self
            .popup_nodes
            .get(&surface_id)
            .map(|node| node.owner_root_id)
            .unwrap_or_else(|| self.root_surface_id_for_surface(surface_id));
        if let Some(visible) = self.session_lock_visibility_override(root_surface_id) {
            return visible;
        }
        self.window_id_for_surface(root_surface_id)
            .is_none_or(|window_id| self.window_is_visible_in_active_scene(window_id))
    }

    pub(in crate::compositor) fn regular_workspace_is_visible_for_frame_work(
        &self,
        workspace: WorkspaceId,
    ) -> bool {
        self.workspace_manager.is_visible(workspace)
            || self
                .workspace_presentation
                .path_contains_workspace(&self.workspace_manager, workspace)
    }

    pub(in crate::compositor) fn workspace_owner_window_id(
        &self,
        window_id: WindowId,
    ) -> Option<WindowId> {
        let mut current = window_id;
        for _ in 0..=self.desktop_windows.len() {
            let window = self.window(current)?;
            if window.management.is_some() {
                return Some(current);
            }
            let parent = window
                .relationships
                .parent
                .or(window.relationships.transient_for)?;
            current = parent;
        }
        None
    }

    /// A user's workspace switch (keybinding or shell) leaves a visible
    /// special workspace like any other workspace, then activates `workspace`.
    /// Returns true when either the special closed or the workspace changed.
    pub(in crate::compositor) fn switch_workspace_leaving_special(
        &mut self,
        workspace: WorkspaceId,
    ) -> bool {
        if !self.workspace_manager.contains(workspace) {
            return false;
        }
        let special_closed = self
            .workspace_manager
            .visible_special_workspace()
            .is_some_and(|special| {
                matches!(
                    self.toggle_special_workspace(special),
                    SpecialWorkspaceToggleOutcome::Closed { .. }
                )
            });
        let switched = matches!(
            self.activate_workspace(workspace),
            WorkspaceSwitchOutcome::Changed { .. }
        );
        special_closed || switched
    }

    pub(in crate::compositor) fn activate_workspace(
        &mut self,
        workspace: WorkspaceId,
    ) -> WorkspaceSwitchOutcome {
        if let Some(outcome) = self.workspace_overview_intercepts_switch(workspace) {
            return outcome;
        }
        self.close_workspace_overview();
        self.restore_desktop_reveal("workspace-switch");
        let previous_output = self.workspace_manager.focused_output();
        let outcome = self.workspace_manager.activate(workspace);
        let previous_workspace = match outcome {
            WorkspaceSwitchOutcome::Changed { previous, .. } => {
                self.note_workspace_left(previous);
                previous
            }
            WorkspaceSwitchOutcome::FocusedOutput { .. } => {
                self.invalidate_vrr_output_focus(previous_output,self.workspace_manager.focused_output());
                self.focus_workspace_on_focused_output();
                return outcome;
            }
            WorkspaceSwitchOutcome::NoChange | WorkspaceSwitchOutcome::UnknownWorkspace => {
                return outcome;
            }
        };
        // The output that switched stopped showing `previous_workspace`; with
        // several outputs that need not be the workspace that had focus.
        let affected_windows = self
            .desktop_windows
            .keys()
            .copied()
            .filter(|window_id| {
                self.workspace_owner_window_id(*window_id)
                    .and_then(|owner_id| self.window(owner_id))
                    .and_then(|window| window.management)
                    .is_some_and(|management| {
                        management.regular_workspace() == Some(previous_workspace)
                    })
            })
            .collect::<Vec<_>>();
        let sampled_at = AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0));
        self.begin_workspace_slide(outcome, sampled_at);
        self.refresh_frame_work_visibility();
        self.workspace_scene_transition_active = true;
        let location = WorkspaceLocation::Regular(workspace);
        let layout_batch = (self.tiled_layout.tree(location).is_some()
            && self.tiled_layout_dirty.contains(&location))
            || self.location_has_deferred_floating_restore(location);
        if layout_batch {
            self.begin_layout_reflow_batch();
            if self.tiled_layout_dirty.contains(&location) {
                let _ = self.reflow_tiled_location(location);
            }
            let _ = self.apply_deferred_floating_restores(location);
        }

        let focused_root = self
            .focused_surface
            .as_ref()
            .map(|surface| self.root_surface_id_for_surface(compositor_surface_id(surface)));
        let focused_layer_surface =
            focused_root.is_some_and(|root| self.layer_surfaces.contains_key(&root));
        let focused_app_leaves = self
            .focused_window_id
            .is_some_and(|window_id| affected_windows.contains(&window_id));
        if !focused_layer_surface && focused_app_leaves {
            self.focused_surface = None;
            self.focused_window_id = None;
            self.clear_keyboard_focus();
        } else if focused_layer_surface {
            self.last_application_keyboard_focus = None;
        }
        self.cancel_workspace_transition_state_for_window_ids(&affected_windows);
        self.rebuild_active_scene_view();
        self.deactivate_pointer_constraints_for_departing_window_ids(
            &affected_windows,
            PointerConstraintDeactivationReason::WorkspaceDeparture,
        );
        self.reconcile_idle_inhibition();
        self.mark_astrea_toplevel_structure_dirty();
        self.queue_workspace_publication_commands();
        self.recompute_layer_keyboard_focus();
        let layer_focus_after_switch = self.focused_surface.as_ref().is_some_and(|surface| {
            self.layer_surfaces
                .contains_key(&self.root_surface_id_for_surface(compositor_surface_id(surface)))
        });
        if !focused_layer_surface && !layer_focus_after_switch {
            let _ = self.focus_topmost_renderable_toplevel();
        }
        self.workspace_scene_transition_active = false;
        self.reconcile_wayland_dnd_target_after_scene_transition();
        self.refresh_pointer_focus_at_last_position();
        self.advance_render_generation(RenderGenerationCause::WorkspaceSwitch);
        if layout_batch {
            let _ = self.finish_layout_reflow_batch();
        }
        self.publish_workspace_state();
        outcome
    }

    /// Output focus moved to an output whose workspace was already visible:
    /// keyboard focus follows to that workspace's topmost window.
    fn focus_workspace_on_focused_output(&mut self) {
        let focused_layer_surface = self.focused_surface.as_ref().is_some_and(|surface| {
            self.layer_surfaces
                .contains_key(&self.root_surface_id_for_surface(compositor_surface_id(surface)))
        });
        if !focused_layer_surface {
            let _ = self.focus_topmost_renderable_toplevel();
        }
        self.mark_astrea_toplevel_structure_dirty();
        self.queue_workspace_publication_commands();
        self.publish_workspace_state();
    }

    pub(in crate::compositor) fn move_window_family_to_workspace(
        &mut self,
        window_id: WindowId,
        workspace: WorkspaceId,
    ) -> bool {
        self.move_window_family_to_location(window_id, WorkspaceLocation::Regular(workspace))
    }

    /// Moves many windows between workspaces in one membership transition.
    pub(in crate::compositor) fn move_windows_to_locations(
        &mut self,
        desired: &HashMap<WindowId, WorkspaceLocation>,
    ) -> bool {
        self.apply_workspace_membership_transition(
            self.plan_workspace_membership_transition(desired),
        )
    }

    fn move_window_family_to_location(
        &mut self,
        window_id: WindowId,
        destination: WorkspaceLocation,
    ) -> bool {
        if let WorkspaceLocation::Regular(workspace) = destination
            && !self.workspace_manager.contains(workspace)
        {
            return false;
        }
        let Some(window) = self.window(window_id) else {
            return false;
        };
        if window.management.is_some_and(|management| {
            [management.location(), destination].into_iter().any(|location| {
                matches!(location, WorkspaceLocation::Regular(workspace) if self.fullscreen_workspace_origin(workspace).is_some())
            })
        }) {
            return false;
        }
        if !window.is_workspace_managed() {
            return false;
        }
        let family_root = self.workspace_family_root(window_id);
        let family = self
            .desktop_windows
            .keys()
            .copied()
            .filter(|candidate| self.window_is_in_family(*candidate, family_root))
            .collect::<Vec<_>>();
        if family.is_empty() {
            return false;
        }
        let desired = family
            .into_iter()
            .filter_map(|family_id| {
                self.window(family_id)
                    .and_then(|window| window.management)
                    .map(|_| (family_id, destination))
            })
            .collect::<HashMap<_, _>>();
        self.apply_workspace_membership_transition(
            self.plan_workspace_membership_transition(&desired),
        )
    }

    /// Leaves the shown special once a window left `location` and nothing is
    /// left in it. Minimized windows still count.
    pub(in crate::compositor) fn leave_special_workspace_if_emptied(
        &mut self,
        location: Option<WorkspaceLocation>,
    ) {
        let Some(location @ WorkspaceLocation::Special(special)) = location else {
            return;
        };
        if self.workspace_manager.visible_special_workspace() != Some(special)
            || self.desktop_windows.values().any(|window| {
                window
                    .management
                    .is_some_and(|management| management.location() == location)
            })
        {
            return;
        }
        self.close_emptied_special_workspace(special);
        if self.focused_window_id.is_none()
            && self.focused_surface.is_none()
            && self.active_exclusive_layer_surface_id().is_none()
        {
            let _ = self.focus_topmost_renderable_toplevel();
        }
    }

    pub(in crate::compositor) fn move_focused_window_to_or_from_special_workspace(
        &mut self,
        id: SpecialWorkspaceId,
    ) -> bool {
        let Some(window_id) = self.focused_window_id else {
            return false;
        };
        let family_root = self.workspace_family_root(window_id);
        let Some(current) = self
            .window(family_root)
            .and_then(|window| window.management)
            .map(|management| management.location())
        else {
            return false;
        };
        let destination = match current {
            WorkspaceLocation::Special(current_special) if current_special == id => {
                WorkspaceLocation::Regular(self.active_workspace())
            }
            WorkspaceLocation::Regular(_) | WorkspaceLocation::Special(_) => {
                WorkspaceLocation::Special(id)
            }
        };
        let moved = self.move_window_family_to_location(window_id, destination);
        if moved {
            self.leave_special_workspace_if_emptied(Some(current));
        }
        moved
    }

    pub(in crate::compositor) fn move_focused_window_to_workspace(
        &mut self,
        workspace: WorkspaceId,
    ) -> bool {
        let Some(window_id) = self.focused_window_id else {
            return false;
        };
        let root = self.workspace_family_root(window_id);
        if self.fullscreen_workspaces.contains_key(&root) {
            return self.move_fullscreen_space_to_workspace(root, workspace);
        }
        let moved = self.move_window_family_to_workspace(window_id, workspace);
        if moved
            && workspace != self.active_workspace()
            && self.animation_control.configuration().follow_moved_window
        {
            // Topmost in the destination, so the switch focuses it.
            let _ = self.raise_window_id(window_id);
            let _ = self.activate_workspace(workspace);
            if self.workspace_window_move_carries() {
                let family_root = self.workspace_family_root(window_id);
                let roots = self
                    .desktop_windows
                    .keys()
                    .copied()
                    .filter(|candidate| self.window_is_in_family(*candidate, family_root))
                    .filter_map(|member| self.window(member).map(|window| window.root_surface_id))
                    .collect::<Vec<_>>();
                self.workspace_presentation.carry(roots);
            }
        }
        moved
    }

    fn cancel_workspace_transition_state_for_window_ids(&mut self, window_ids: &[WindowId]) {
        let root_surface_ids = window_ids
            .iter()
            .filter_map(|window_id| self.window(*window_id).map(|window| window.root_surface_id))
            .collect::<Vec<_>>();
        if self
            .window_interaction
            .is_some_and(|interaction| window_ids.contains(&interaction.window_id))
            && let Some(interaction) = self.window_interaction
        {
            self.end_window_interaction_by_id_with_reason(
                interaction.id,
                WindowInteractionEndReason::WorkspaceSwitch,
            );
        }
        if self.pointer_surface.as_ref().is_some_and(|surface| {
            let surface_id = compositor_surface_id(surface);
            root_surface_ids.contains(&self.root_surface_id_for_surface(surface_id))
        }) {
            self.invalidate_locked_relative_recipient_cache();
        }
        let preserved_dnd_grab_surface = self
            .implicit_pointer_grab
            .as_ref()
            .filter(|grab| {
                root_surface_ids.contains(&grab.root_surface_id)
                    && self.wayland_dnd_grab_owns_held_gesture(grab)
            })
            .map(|grab| (grab.root_surface_id, compositor_surface_id(&grab.surface)));
        if self.implicit_pointer_grab.as_ref().is_some_and(|grab| {
            root_surface_ids.contains(&grab.root_surface_id)
                || root_surface_ids.contains(
                    &self.root_surface_id_for_surface(compositor_surface_id(&grab.surface)),
                )
        }) && preserved_dnd_grab_surface.is_none()
        {
            self.end_implicit_pointer_grab("workspace-switch");
        }
        self.held_pointer_buttons.retain(|press| {
            preserved_dnd_grab_surface.is_some_and(|(root_surface_id, surface_id)| {
                press.root_surface_id == root_surface_id
                    && compositor_surface_id(&press.surface) == surface_id
            }) || (!root_surface_ids.contains(&press.root_surface_id)
                && !window_ids
                    .iter()
                    .any(|window_id| press.window_id == Some(*window_id)))
        });
        if self.last_pointer_press.as_ref().is_some_and(|press| {
            let departing = root_surface_ids.contains(&press.root_surface_id)
                || window_ids
                    .iter()
                    .any(|window_id| press.window_id == Some(*window_id));
            let still_owned =
                preserved_dnd_grab_surface.is_some_and(|(root_surface_id, surface_id)| {
                    press.root_surface_id == root_surface_id
                        && compositor_surface_id(&press.surface) == surface_id
                        && self.held_pointer_buttons.iter().any(|held| {
                            held.button == press.button
                                && held.root_surface_id == root_surface_id
                                && compositor_surface_id(&held.surface) == surface_id
                        })
                });
            departing && !still_owned
        }) {
            self.last_pointer_press = None;
        }
        self.clear_popup_grab_for_surface_ids(&root_surface_ids);
    }

    fn wayland_dnd_grab_owns_held_gesture(&self, grab: &ImplicitPointerGrab) -> bool {
        if grab.routing != ImplicitPointerRouting::WaylandDnd {
            return false;
        }

        let grab_surface_id = compositor_surface_id(&grab.surface);
        if !grab.surface.is_alive()
            || self.root_surface_id_for_surface(grab_surface_id) != grab.root_surface_id
            || !self
                .renderable_surfaces
                .iter()
                .any(|surface| surface.surface_id == grab_surface_id)
            || !self.held_pointer_buttons.iter().any(|press| {
                press.root_surface_id == grab.root_surface_id
                    && compositor_surface_id(&press.surface) == grab_surface_id
                    && press.surface.is_alive()
                    && press
                        .surface
                        .client()
                        .zip(grab.surface.client())
                        .is_some_and(|(press_client, grab_client)| {
                            press_client.id() == grab_client.id()
                        })
            })
        {
            return false;
        }

        let Some(active) = self.active_drag.as_ref() else {
            // Cancellation ends the transfer, not the still-held physical
            // gesture. The verified Wayland DnD grab remains its owner until
            // the final button release removes this routing state.
            return true;
        };
        let Some(origin_surface) = active.origin.wayland_origin_surface() else {
            return false;
        };
        let origin_surface_id = compositor_surface_id(origin_surface);
        let same_client = origin_surface
            .client()
            .zip(grab.surface.client())
            .is_some_and(|(origin, grab)| origin.id() == grab.id());

        matches!(
            &active.id,
            crate::xwayland::CanonicalDndSessionId::Wayland(_)
        ) && active.lifecycle_driver == DragLifecycleDriver::WaylandImplicitPointerGrab
            && active.phase == DragSessionPhase::Dragging
            && origin_surface.is_alive()
            && self.root_surface_id_for_surface(origin_surface_id) == grab.root_surface_id
            && same_client
    }

    fn plan_workspace_membership_transition(
        &self,
        desired: &HashMap<WindowId, WorkspaceLocation>,
    ) -> WorkspaceMembershipTransition {
        let changes = desired
            .iter()
            .filter_map(|(window_id, new)| {
                let previous = self.window(*window_id)?.management?.location();
                (previous != *new).then_some(WindowWorkspaceChange {
                    window_id: *window_id,
                    previous,
                    new: *new,
                })
            })
            .collect::<Vec<_>>();
        let active_scene_changed = changes.iter().any(|change| {
            let previous_visible = self.location_is_visible_in_active_scene(change.previous);
            let new_visible = self.location_is_visible_in_active_scene(change.new);
            (previous_visible != new_visible) || (previous_visible && new_visible)
        });
        WorkspaceMembershipTransition {
            changes,
            active_scene_changed,
        }
    }

    fn location_is_visible_in_active_scene(&self, location: WorkspaceLocation) -> bool {
        match location {
            WorkspaceLocation::Regular(workspace) => self.workspace_manager.is_visible(workspace),
            WorkspaceLocation::Special(special) => {
                self.workspace_manager.visible_special_workspace() == Some(special)
            }
        }
    }

    fn apply_workspace_membership_transition(
        &mut self,
        transition: WorkspaceMembershipTransition,
    ) -> bool {
        if transition.changes.is_empty() {
            return false;
        }
        let tiled_changes = transition
            .changes
            .iter()
            .filter_map(|change| {
                self.window(change.window_id)
                    .and_then(|window| window.management)
                    .filter(|management| management.layout() == LayoutMembership::Tiled)
                    .map(|_| (change.window_id, change.previous, change.new))
            })
            .collect::<Vec<_>>();
        let layout_batch = tiled_changes.iter().any(|(_, previous, new)| {
            self.location_is_visible_in_active_scene(*previous)
                || self.location_is_visible_in_active_scene(*new)
        });
        let prepared_tiled_migration = if tiled_changes.is_empty() {
            None
        } else {
            let Some(prepared) = self.migrate_tiled_layouts(&tiled_changes) else {
                return false;
            };
            Some(prepared)
        };
        if transition.active_scene_changed {
            self.workspace_scene_transition_active = true;
        }
        if layout_batch {
            self.begin_layout_reflow_batch();
        }
        if let Some(prepared) = prepared_tiled_migration.as_ref() {
            self.commit_prepared_tiled_migration(prepared);
        }
        let departing_window_ids = transition
            .changes
            .iter()
            .filter_map(|change| {
                (self.location_is_visible_in_active_scene(change.previous)
                    && !self.location_is_visible_in_active_scene(change.new))
                .then_some(change.window_id)
            })
            .collect::<Vec<_>>();
        let workspace_presence_changed = transition.changes.iter().any(|change| {
            matches!(change.previous, WorkspaceLocation::Regular(_))
                || matches!(change.new, WorkspaceLocation::Regular(_))
        });
        for change in &transition.changes {
            if let Some(window) = self.window_mut(change.window_id) {
                window.management = window
                    .management
                    .map(|management| management.with_location(change.new));
            }
            if self
                .window(change.window_id)
                .is_some_and(|window| matches!(window.backend, WindowBackend::X11(_)))
            {
                let command = match change.new {
                    WorkspaceLocation::Regular(workspace) => {
                        crate::compositor::window_backend::WindowBackendCommand::SetWorkspace {
                            window: change.window_id,
                            workspace: workspace.to_ewmh(),
                        }
                    }
                    WorkspaceLocation::Special(_) => {
                        crate::compositor::window_backend::WindowBackendCommand::ClearWorkspace {
                            window: change.window_id,
                        }
                    }
                };
                self.backend_commands.push(command);
            }
            self.mark_astrea_toplevel_dirty(change.window_id);
        }
        if workspace_presence_changed {
            self.mark_astrea_toplevel_structure_dirty();
        }
        if let Some(prepared) = prepared_tiled_migration {
            let _ = self.apply_prepared_tiled_migration(prepared);
        }
        if transition.active_scene_changed {
            self.cancel_workspace_transition_state_for_window_ids(&departing_window_ids);
        }
        if !transition.active_scene_changed {
            self.rebuild_scene_work_index();
            if layout_batch {
                let _ = self.finish_layout_reflow_batch();
            }
            return true;
        }
        self.rebuild_active_scene_view();
        self.deactivate_pointer_constraints_for_departing_window_ids(
            &departing_window_ids,
            PointerConstraintDeactivationReason::WindowMovedOffScene,
        );
        self.reconcile_idle_inhibition();
        self.mark_astrea_toplevel_structure_dirty();
        if self
            .focused_window_id
            .is_some_and(|window_id| !self.window_is_visible_in_active_scene(window_id))
        {
            self.focused_surface = None;
            self.focused_window_id = None;
            self.clear_keyboard_focus();
        }
        if self.active_exclusive_layer_surface_id().is_none() && self.focused_window_id.is_none() {
            let _ = self.focus_topmost_renderable_toplevel();
        } else {
            self.recompute_layer_keyboard_focus();
        }
        self.workspace_scene_transition_active = false;
        self.reconcile_wayland_dnd_target_after_scene_transition();
        self.refresh_pointer_focus_at_last_position();
        self.advance_render_generation(RenderGenerationCause::WorkspaceMove);
        if layout_batch {
            let _ = self.finish_layout_reflow_batch();
        }
        true
    }

    fn workspace_family_root(&self, window_id: WindowId) -> WindowId {
        let mut current = window_id;
        for _ in 0..=self.desktop_windows.len() {
            let Some(parent) = self.window(current).and_then(|window| {
                window
                    .relationships
                    .parent
                    .or(window.relationships.transient_for)
            }) else {
                return current;
            };
            current = parent;
        }
        current
    }

    fn window_is_in_family(&self, candidate: WindowId, root: WindowId) -> bool {
        let mut current = candidate;
        for _ in 0..=self.desktop_windows.len() {
            if current == root {
                return true;
            }
            let Some(window) = self.window(current) else {
                return false;
            };
            let Some(parent) = window
                .relationships
                .parent
                .or(window.relationships.transient_for)
            else {
                return false;
            };
            current = parent;
        }
        false
    }

    pub(in crate::compositor) fn reconcile_workspace_inheritance(&mut self) {
        let window_ids = self.desktop_windows.keys().copied().collect::<Vec<_>>();
        let mut desired = HashMap::with_capacity_and_hasher(window_ids.len(), Default::default());
        let mut resolving = HashSet::default();
        for window_id in window_ids {
            let _ = self.resolve_inherited_workspace(window_id, &mut desired, &mut resolving);
        }
        let transition = self.plan_workspace_membership_transition(&desired);
        self.apply_workspace_membership_transition(transition);
        // Auxiliary surfaces have no independent WorkspaceLocation. Rebuild
        // their derived scene owner whenever canonical parentage/transient
        // links change, even when no managed-root membership field changed.
        self.refresh_active_scene_surface_order();
        self.rebuild_scene_work_index();
    }

    fn resolve_inherited_workspace(
        &self,
        window_id: WindowId,
        desired: &mut HashMap<WindowId, WorkspaceLocation>,
        resolving: &mut HashSet<WindowId>,
    ) -> Option<WorkspaceLocation> {
        if let Some(workspace) = desired.get(&window_id).copied() {
            return Some(workspace);
        }
        if !resolving.insert(window_id) {
            return self
                .window(window_id)
                .and_then(|window| window.management.map(|management| management.location()));
        }
        let result = self.window(window_id).and_then(|window| {
            let parent_id = window
                .relationships
                .parent
                .or(window.relationships.transient_for);
            let inherited = parent_id
                .and_then(|parent| self.resolve_inherited_workspace(parent, desired, resolving));
            let own_location = window.management.map(|management| management.location());
            inherited.or(own_location)
        });
        resolving.remove(&window_id);
        if let Some(workspace) = result {
            desired.insert(window_id, workspace);
        }
        result
    }

    pub(in crate::compositor) fn queue_workspace_publication_commands(&mut self) {
        let (output_width, output_height) = self.output_dimensions();
        self.backend_commands.push(
            crate::compositor::window_backend::WindowBackendCommand::PublishWorkspaceState {
                workspace_count: self.workspace_manager.workspace_count(),
                current_workspace: self.active_workspace().to_ewmh(),
                output_width,
                output_height,
            },
        );
    }
}
