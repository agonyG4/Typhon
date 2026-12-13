use crate::compositor::state::special_workspace_presentation::SpecialWorkspacePresentationSample;
use crate::compositor::{PopupLifecycle, RenderableSurface, SceneNodeId};
use crate::presentation_animation::{AnimationCurve, AnimationTime, SpringSpec};
use crate::wm::{
    SpecialWorkspaceId, WorkspaceId, WorkspaceLocation, WorkspaceManager, WorkspaceSwitchOutcome,
};
use std::collections::HashMap;
use std::num::NonZeroU64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum WorkspacePresentationFallbackReason {
    FullscreenTransition,
}

impl WorkspacePresentationFallbackReason {
    const fn id(self) -> &'static str {
        match self {
            Self::FullscreenTransition => "fullscreen_transition",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorkspacePresentationTransitionId(NonZeroU64);

impl WorkspacePresentationTransitionId {
    pub const fn new(value: u64) -> Self {
        Self(NonZeroU64::new(value).expect("workspace transition IDs are non-zero"))
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspaceLogicalClip {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspacePresentationParticipant {
    pub workspace: WorkspaceId,
    pub workspace_index: usize,
    pub offset_units: f64,
    pub translation_x: f64,
    pub translation_y: f64,
    pub logical_cell_clip: WorkspaceLogicalClip,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkspacePresentationSample {
    pub transition_id: WorkspacePresentationTransitionId,
    pub sampled_at: AnimationTime,
    pub position: f64,
    pub velocity: f64,
    pub target_position: f64,
    pub target_workspace: WorkspaceId,
    pub mathematically_settled: bool,
    pub participants: Vec<WorkspacePresentationParticipant>,
    pub signature: u64,
}

/// A second copy of the wallpaper drawn `offset_x` logical pixels from the
/// first while it slides with the workspaces. The wallpaper is shared by every
/// workspace, so the outgoing and incoming cells each need their own copy,
/// which is how KWin's slide paints the desktop background per desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct WallpaperEcho {
    pub owner_roots: Vec<u32>,
    pub offset_x: f64,
}

impl WallpaperEcho {
    pub fn fold_signature(&self, signature: u64) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut signature = (signature ^ self.offset_x.to_bits()).wrapping_mul(PRIME);
        for root in &self.owner_roots {
            signature = (signature ^ u64::from(*root)).wrapping_mul(PRIME);
        }
        signature
    }
}

#[derive(Debug, Clone)]
pub struct WorkspaceFramePresentationScene {
    /// `None` when the frame has no regular workspace slide.
    pub workspace_sample: Option<WorkspacePresentationSample>,
    /// `None` when the frame has no special workspace motion.
    pub special_sample: Option<SpecialWorkspacePresentationSample>,
    pub surfaces: Vec<RenderableSurface>,
    pub scene_node_ids: Vec<SceneNodeId>,
    pub presentation_owner_root_surface_ids: Vec<u32>,
    pub workspace_by_owner_root: HashMap<u32, WorkspaceId>,
    pub special_by_owner_root: HashMap<u32, SpecialWorkspaceId>,
    pub surface_origins: Vec<(i32, i32)>,
    pub popup_surface_ids: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::compositor) struct WorkspacePresentationTransition {
    pub id: WorkspacePresentationTransitionId,
    pub start_position: f64,
    pub target_position: f64,
    pub start_velocity: f64,
    pub started_at: AnimationTime,
    pub curve: AnimationCurve,
    pub target_workspace: WorkspaceId,
}

impl WorkspacePresentationTransition {
    pub const fn new(
        id: WorkspacePresentationTransitionId,
        start_position: f64,
        target_position: f64,
        start_velocity: f64,
        started_at: AnimationTime,
        curve: AnimationCurve,
        target_workspace: WorkspaceId,
    ) -> Self {
        Self {
            id,
            start_position,
            target_position,
            start_velocity,
            started_at,
            curve,
            target_workspace,
        }
    }

    pub fn retarget(
        self,
        id: WorkspacePresentationTransitionId,
        target_workspace: WorkspaceId,
        target_position: f64,
        started_at: AnimationTime,
        curve: AnimationCurve,
    ) -> Self {
        let (start_position, start_velocity, _) = self.sample_motion(started_at);
        Self::new(
            id,
            start_position,
            target_position,
            start_velocity,
            started_at,
            curve,
            target_workspace,
        )
    }

    #[cfg(test)]
    pub fn sample_at(
        self,
        workspaces: &WorkspaceManager,
        sampled_at: AnimationTime,
        logical_output_width: f64,
        logical_output_height: f64,
    ) -> WorkspacePresentationSample {
        self.sample_on_axis(
            workspaces,
            sampled_at,
            logical_output_width,
            logical_output_height,
            false,
        )
    }

    /// Samples the slide along the horizontal axis, or the vertical one when
    /// `vertical` is set: workspaces then stack top to bottom.
    pub fn sample_on_axis(
        self,
        workspaces: &WorkspaceManager,
        sampled_at: AnimationTime,
        logical_output_width: f64,
        logical_output_height: f64,
        vertical: bool,
    ) -> WorkspacePresentationSample {
        let (position, velocity, mathematically_settled) = self.sample_motion(sampled_at);
        let mut participants = Vec::with_capacity(2);
        if logical_output_width.is_finite()
            && logical_output_height.is_finite()
            && logical_output_width > 0.0
            && logical_output_height > 0.0
        {
            for workspace in workspaces.workspaces() {
                let Some(workspace_index) = workspaces.workspace_axis_position(workspace) else {
                    continue;
                };
                let offset_units = workspace_index - position;
                let cell_right = offset_units + 1.0;
                if cell_right <= 0.0 || offset_units >= 1.0 {
                    continue;
                }
                let visible_start = offset_units.max(0.0);
                let visible_end = cell_right.min(1.0);
                let (translation_x, translation_y, logical_cell_clip) = if vertical {
                    (
                        0.0,
                        offset_units * logical_output_height,
                        WorkspaceLogicalClip {
                            x: 0.0,
                            y: visible_start * logical_output_height,
                            width: logical_output_width,
                            height: (visible_end - visible_start) * logical_output_height,
                        },
                    )
                } else {
                    (
                        offset_units * logical_output_width,
                        0.0,
                        WorkspaceLogicalClip {
                            x: visible_start * logical_output_width,
                            y: 0.0,
                            width: (visible_end - visible_start) * logical_output_width,
                            height: logical_output_height,
                        },
                    )
                };
                participants.push(WorkspacePresentationParticipant {
                    workspace,
                    workspace_index: workspace_index as usize,
                    offset_units,
                    translation_x,
                    translation_y,
                    logical_cell_clip,
                });
            }
        }
        debug_assert!(participants.len() <= 2);
        let signature = workspace_sample_signature(
            self.id,
            position,
            self.target_position,
            self.target_workspace,
            &participants,
        );
        WorkspacePresentationSample {
            transition_id: self.id,
            sampled_at,
            position,
            velocity,
            target_position: self.target_position,
            target_workspace: self.target_workspace,
            mathematically_settled,
            participants,
            signature,
        }
    }

    fn sample_motion(self, at: AnimationTime) -> (f64, f64, bool) {
        sample_slide_motion(
            self.start_position,
            self.target_position,
            self.start_velocity,
            self.started_at,
            self.curve,
            at,
        )
    }
}

/// The one spring every desktop-level motion uses: workspace slides, special
/// workspaces and the workspace overview, so they all move alike.
pub(in crate::compositor) fn workspace_spring() -> SpringSpec {
    SpringSpec::new(300.0, 38.1051)
}

/// Spring curve shared by every workspace-slide presentation (regular
/// workspaces and special workspaces), scaled by the configured speed.
pub(in crate::compositor) fn workspace_slide_curve(speed: f64) -> AnimationCurve {
    crate::animation_control::scale_curve(
        AnimationCurve::spring(workspace_spring().with_settlement(0.0001, 0.002)),
        speed,
    )
}

/// [`workspace_spring`] settled for a 0..1 progress instead of workspace
/// positions: 0.002 is a fraction of a pixel of the motion and of opacity, so
/// it does not spend ~90 invisible frames in its tail.
pub(in crate::compositor) fn workspace_progress_curve(speed: f64) -> AnimationCurve {
    crate::animation_control::scale_curve(
        AnimationCurve::spring(workspace_spring().with_settlement(0.002, 0.05)),
        speed,
    )
}

/// Samples one scalar slide motion as `(position, velocity, settled)`. Once
/// settled or crossed, the position is pinned to the target.
pub(in crate::compositor) fn sample_slide_motion(
    start_position: f64,
    target_position: f64,
    start_velocity: f64,
    started_at: AnimationTime,
    curve: AnimationCurve,
    at: AnimationTime,
) -> (f64, f64, bool) {
    let elapsed = at.elapsed_seconds(started_at);
    // An easing curve always keeps its own shape: a retarget restarts it from
    // the current position, as Hyprland does. Carrying the old velocity
    // through a Hermite blend overshot past the rest position and back, which
    // read as a jump on rapid toggles. Springs carry velocity naturally.
    let preserve_start_velocity = !matches!(curve, AnimationCurve::Easing { .. });
    let (position, velocity, settled) = curve.sample_scalar(
        start_position,
        target_position,
        start_velocity,
        elapsed,
        preserve_start_velocity,
    );
    let crossed_target = if target_position > start_position {
        position >= target_position
    } else if target_position < start_position {
        position <= target_position
    } else {
        true
    };
    if settled || crossed_target {
        (target_position, 0.0, true)
    } else {
        (position, velocity, false)
    }
}

#[derive(Debug, Clone)]
pub(in crate::compositor) struct WorkspacePresentationState {
    transition: Option<WorkspacePresentationTransition>,
    next_transition_id: u64,
    /// Workspaces slide top to bottom instead of left to right.
    vertical: bool,
    /// Presentation owner roots of a window carried to the target workspace:
    /// they stay on screen, untranslated and unclipped, while the slide runs.
    carried_roots: Vec<u32>,
    /// A closing fullscreen Space may have its number reused immediately.
    /// Do not show that new desktop in the outgoing cell of the slide.
    suppressed_departing_cell: Option<WorkspaceId>,
}

impl Default for WorkspacePresentationState {
    fn default() -> Self {
        Self {
            transition: None,
            next_transition_id: 1,
            vertical: false,
            carried_roots: Vec::new(),
            suppressed_departing_cell: None,
        }
    }
}

impl WorkspacePresentationState {
    pub fn activate_for_switch(
        &mut self,
        outcome: WorkspaceSwitchOutcome,
        workspaces: &WorkspaceManager,
        started_at: AnimationTime,
        curve: AnimationCurve,
    ) -> Option<WorkspacePresentationTransitionId> {
        let WorkspaceSwitchOutcome::Changed { previous, current } = outcome else {
            return None;
        };
        let start_position = workspaces.workspace_axis_position(previous)?;
        let target_position = workspaces.workspace_axis_position(current)?;
        let id = WorkspacePresentationTransitionId::new(self.next_transition_id);
        let transition = match self.transition {
            Some(transition) => {
                transition.retarget(id, current, target_position, started_at, curve)
            }
            None => WorkspacePresentationTransition::new(
                id,
                start_position,
                target_position,
                0.0,
                started_at,
                curve,
                current,
            ),
        };
        self.transition = Some(transition);
        self.next_transition_id = self.next_transition_id.saturating_add(1).max(1);
        // A plain switch drops any carry; a carried move sets it again after.
        self.carried_roots.clear();
        self.suppressed_departing_cell = None;
        Some(id)
    }

    /// Sets the slide axis for the transition about to start. A transition in
    /// flight keeps sampling on the axis it started with until it is retargeted.
    pub fn set_vertical(&mut self, vertical: bool) {
        self.vertical = vertical;
    }

    pub const fn is_vertical(&self) -> bool {
        self.vertical
    }

    pub const fn transition(&self) -> Option<&WorkspacePresentationTransition> {
        self.transition.as_ref()
    }

    #[cfg(test)]
    pub(super) fn set_transition_started_at_for_test(&mut self, started_at: AnimationTime) {
        self.transition
            .as_mut()
            .expect("active transition")
            .started_at = started_at;
    }

    #[cfg(test)]
    pub const fn next_transition_id(&self) -> u64 {
        self.next_transition_id
    }

    pub fn sample_at(
        &self,
        workspaces: &WorkspaceManager,
        sampled_at: AnimationTime,
        logical_output_width: f64,
        logical_output_height: f64,
    ) -> Option<WorkspacePresentationSample> {
        self.transition.map(|transition| {
            transition.sample_on_axis(
                workspaces,
                sampled_at,
                logical_output_width,
                logical_output_height,
                self.vertical,
            )
        })
    }

    pub fn path_contains_workspace(
        &self,
        workspaces: &WorkspaceManager,
        workspace: WorkspaceId,
    ) -> bool {
        let Some(transition) = self.transition else {
            return false;
        };
        let Some(index) = workspaces.workspace_axis_position(workspace) else {
            return false;
        };
        let lower = transition.start_position.min(transition.target_position);
        let upper = transition.start_position.max(transition.target_position);
        index > lower - 1.0 && index < upper + 1.0
    }

    pub fn retire_if_rendered(&mut self, sample: &WorkspacePresentationSample) -> bool {
        let matching_settled_sample = self.transition.is_some_and(|transition| {
            transition.id == sample.transition_id && sample.mathematically_settled
        });
        if matching_settled_sample {
            self.transition = None;
            self.carried_roots.clear();
            self.suppressed_departing_cell = None;
        }
        matching_settled_sample
    }

    pub fn clear(&mut self) -> bool {
        self.carried_roots.clear();
        self.suppressed_departing_cell = None;
        self.transition.take().is_some()
    }

    /// Carries these owner roots through the transition in flight.
    pub fn carry(&mut self, mut roots: Vec<u32>) {
        if self.transition.is_none() {
            return;
        }
        roots.sort_unstable();
        roots.dedup();
        self.carried_roots = roots;
    }

    pub fn suppress_departing_cell(&mut self, workspace: WorkspaceId) {
        if self
            .transition
            .is_some_and(|transition| transition.target_workspace != workspace)
        {
            self.suppressed_departing_cell = Some(workspace);
        }
    }

    pub fn carries(&self, owner_root: u32) -> bool {
        self.carried_roots.binary_search(&owner_root).is_ok()
    }
}

impl crate::compositor::CompositorState {
    /// A second fullscreen request during the exit slide reverses that same
    /// motion. Unrelated workspace slides keep the existing settle policy.
    pub(super) fn prepare_workspace_presentation_for_fullscreen_entry(
        &mut self,
        root_surface_id: u32,
    ) {
        if self
            .workspace_presentation
            .suppressed_departing_cell
            .is_some()
            && self.workspace_presentation.carries(root_surface_id)
        {
            return;
        }
        self.settle_workspace_presentation_for_incompatible_transition(
            WorkspacePresentationFallbackReason::FullscreenTransition,
        );
    }

    pub(in crate::compositor) fn settle_workspace_presentation_for_incompatible_transition(
        &mut self,
        reason: WorkspacePresentationFallbackReason,
    ) -> bool {
        if !self.workspace_presentation.clear() {
            return false;
        }
        self.refresh_frame_work_visibility();
        eprintln!(
            "typhon.workspace_slide event=settled reason={}",
            reason.id()
        );
        true
    }

    pub(in crate::compositor) fn retire_workspace_presentation_if_rendered(
        &mut self,
        sample: &WorkspacePresentationSample,
    ) -> bool {
        let retired = self.workspace_presentation.retire_if_rendered(sample);
        if retired {
            self.refresh_frame_work_visibility();
        }
        retired
    }

    pub(in crate::compositor) fn workspace_frame_presentation_scene_at(
        &self,
        sampled_at: AnimationTime,
    ) -> Option<WorkspaceFramePresentationScene> {
        let overview = self.workspace_overview_on_presenting_output();
        let workspace_sample = self.workspace_presentation.sample_at(
            &self.workspace_manager,
            sampled_at,
            f64::from(self.output_size.width),
            f64::from(self.output_size.height),
        );
        let special_sample = if overview {
            None
        } else {
            self.special_workspace_presentation_sample_at(sampled_at)
        };
        if !overview && workspace_sample.is_none() && special_sample.is_none() {
            return None;
        }
        let mut surfaces = self
            .renderable_surfaces
            .iter()
            .enumerate()
            .filter(|(_, surface)| {
                if overview {
                    let root = self.root_surface_id_for_surface(surface.surface_id);
                    return !self.popup_nodes.contains_key(&root)
                        && self.workspace_overview_surface_is_visible(surface.surface_id);
                }
                self.surface_is_visible_in_workspace_frame(
                    surface.surface_id,
                    workspace_sample.as_ref(),
                    special_sample.as_ref(),
                )
            })
            .map(|(position, surface)| (position, surface.clone()))
            .collect::<Vec<_>>();
        surfaces.sort_by_key(|(position, surface)| {
            self.workspace_frame_root_stack_key(
                self.root_surface_id_for_surface(surface.surface_id),
                self.presentation_owner_root_for_surface(surface.surface_id),
                *position,
            )
        });
        let mut surfaces = surfaces
            .into_iter()
            .map(|(_, surface)| surface)
            .collect::<Vec<_>>();
        if overview {
            // Raise every live surface belonging to the lifted desktop card,
            // preserving the stacking order of windows within that workspace.
            surfaces.sort_by_key(|surface| {
                self.workspace_overview_raised_card_root(
                    self.presentation_owner_root_for_surface(surface.surface_id),
                )
            });
            if let Some(root) = self.workspace_overview_dragged_root() {
                // Paint the dragged window above workspace cards.
                surfaces.sort_by_key(|surface| {
                    self.presentation_owner_root_for_surface(surface.surface_id) == root
                });
            }
        }
        let scene_node_ids = surfaces
            .iter()
            .map(|surface| {
                self.scene_node_id_for_surface(surface.surface_id)
                    .expect("workspace presentation surface has no canonical scene node")
            })
            .collect::<Vec<_>>();
        let presentation_owner_root_surface_ids = surfaces
            .iter()
            .map(|surface| self.presentation_owner_root_for_surface(surface.surface_id))
            .collect::<Vec<_>>();
        let workspace_by_owner_root = presentation_owner_root_surface_ids
            .iter()
            .copied()
            // A carried window is not part of either sliding cell.
            .filter(|owner_root| !self.workspace_presentation.carries(*owner_root))
            .filter_map(|owner_root| {
                self.regular_workspace_for_presentation_owner(owner_root)
                    .map(|workspace| (owner_root, workspace))
            })
            .collect();
        let special_by_owner_root = presentation_owner_root_surface_ids
            .iter()
            .copied()
            .filter_map(|owner_root| {
                self.special_workspace_for_presentation_owner(owner_root)
                    .map(|special| (owner_root, special))
            })
            .collect();
        let surface_origins = crate::compositor::render::surface_origins(&surfaces);
        let mut popup_surface_ids = self
            .popup_surfaces
            .keys()
            .copied()
            .filter(|surface_id| {
                self.popup_nodes.get(surface_id).is_some_and(|node| {
                    !overview
                        && node.lifecycle == PopupLifecycle::Alive
                        && node.mapped
                        && self.surface_is_visible_in_workspace_frame(
                            *surface_id,
                            workspace_sample.as_ref(),
                            special_sample.as_ref(),
                        )
                })
            })
            .collect::<Vec<_>>();
        popup_surface_ids.sort_unstable();

        Some(WorkspaceFramePresentationScene {
            workspace_sample,
            special_sample,
            surfaces,
            scene_node_ids,
            presentation_owner_root_surface_ids,
            workspace_by_owner_root,
            special_by_owner_root,
            surface_origins,
            popup_surface_ids,
        })
    }

    /// Background-layer roots that move with a regular workspace slide; empty
    /// unless the wallpaper slide is on.
    pub(in crate::compositor) fn sliding_wallpaper_roots(&self) -> Vec<u32> {
        // The wallpaper echo fills a horizontal neighbour cell only.
        if !self.animation_control.configuration().slide_wallpaper
            || self.workspace_presentation.is_vertical()
        {
            return Vec::new();
        }
        let mut roots = self
            .layer_surfaces
            .iter()
            .filter(|(_, role)| {
                role.committed.layer == crate::compositor::layer_shell::Layer::Background
            })
            .map(|(root, _)| *root)
            .collect::<Vec<_>>();
        roots.sort_unstable();
        roots
    }

    pub(in crate::compositor) fn regular_workspace_for_presentation_owner(
        &self,
        owner_root: u32,
    ) -> Option<WorkspaceId> {
        let window_id = self.window_id_for_surface(owner_root)?;
        let owner_id = self
            .workspace_owner_window_id(window_id)
            .unwrap_or(window_id);
        let window = self.window(owner_id)?;
        match window.management.map(|management| management.location())? {
            WorkspaceLocation::Regular(workspace) => Some(workspace),
            WorkspaceLocation::Special(_) => None,
        }
    }

    pub(super) fn special_workspace_for_presentation_owner(
        &self,
        owner_root: u32,
    ) -> Option<SpecialWorkspaceId> {
        let window_id = self.window_id_for_surface(owner_root)?;
        let owner_id = self
            .workspace_owner_window_id(window_id)
            .unwrap_or(window_id);
        let window = self.window(owner_id)?;
        match window.management.map(|management| management.location())? {
            WorkspaceLocation::Special(special) => Some(special),
            WorkspaceLocation::Regular(_) => None,
        }
    }

    /// A surface is in the frame scene when the active scene shows it, or when
    /// it belongs to a regular workspace participating in the slide, or when
    /// it belongs to a special workspace whose out-animation is still running.
    fn surface_is_visible_in_workspace_frame(
        &self,
        surface_id: u32,
        regular: Option<&WorkspacePresentationSample>,
        special: Option<&SpecialWorkspacePresentationSample>,
    ) -> bool {
        let presentation_owner = self.presentation_owner_root_for_surface(surface_id);
        if let Some(window_id) = self.window_id_for_surface(presentation_owner) {
            let owner_id = self
                .workspace_owner_window_id(window_id)
                .unwrap_or(window_id);
            if let Some(window) = self.window(owner_id) {
                if window.state.is_minimized() {
                    return false;
                }
                // A carried window rides above the slide for its whole length,
                // even while its destination cell is still off screen (a move
                // across an intermediate workspace).
                if regular.is_some() && self.workspace_presentation.carries(presentation_owner) {
                    return true;
                }
                match window.management.map(|management| management.location()) {
                    Some(WorkspaceLocation::Regular(workspace)) => {
                        if let Some(sample) = regular {
                            if self.workspace_presentation.suppressed_departing_cell
                                == Some(workspace)
                            {
                                return false;
                            }
                            return sample
                                .participants
                                .iter()
                                .any(|participant| participant.workspace == workspace);
                        }
                    }
                    Some(WorkspaceLocation::Special(special_id)) => {
                        if special.is_some_and(|sample| sample.is_departing(special_id)) {
                            return true;
                        }
                    }
                    None => {}
                }
            }
        }
        self.surface_is_visible_in_active_scene(surface_id)
    }
}

fn workspace_sample_signature(
    transition_id: WorkspacePresentationTransitionId,
    position: f64,
    target_position: f64,
    target_workspace: WorkspaceId,
    participants: &[WorkspacePresentationParticipant],
) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut signature = OFFSET;
    let mut mix = |value: u64| {
        signature ^= value;
        signature = signature.wrapping_mul(PRIME);
    };
    mix(transition_id.get());
    mix(position.to_bits());
    mix(target_position.to_bits());
    mix(u64::from(target_workspace.raw()));
    for participant in participants {
        mix(u64::from(participant.workspace.raw()));
        mix(participant.workspace_index as u64);
        mix(participant.offset_units.to_bits());
        mix(participant.translation_x.to_bits());
        mix(participant.translation_y.to_bits());
        mix(participant.logical_cell_clip.x.to_bits());
        mix(participant.logical_cell_clip.y.to_bits());
        mix(participant.logical_cell_clip.width.to_bits());
        mix(participant.logical_cell_clip.height.to_bits());
    }
    signature
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation_animation::{AnimationTime, SpringSpec};
    use crate::wm::{WorkspaceId, WorkspaceManager, WorkspaceSwitchOutcome};

    fn slide_curve() -> AnimationCurve {
        AnimationCurve::spring(SpringSpec::new(300.0, 38.1051).with_settlement(0.0001, 0.002))
    }

    fn workspace(value: u32) -> WorkspaceId {
        WorkspaceId::new(value).unwrap()
    }

    fn enable_workspace_slide(compositor: &mut crate::compositor::CompositorState) {
        let mut configuration = crate::animation_control::AnimationConfiguration {
            enabled: true,
            ..crate::animation_control::AnimationConfiguration::default()
        };
        configuration.overrides.insert(
            crate::animation_control::AnimationSlot::WorkspaceSwitch,
            crate::animation_control::AnimationEffect::WorkspaceSlide,
        );
        compositor
            .set_animation_configuration(configuration)
            .expect("enable workspace slide");
    }

    fn fixed_transition(
        position: f64,
        target_workspace: WorkspaceId,
    ) -> WorkspacePresentationTransition {
        WorkspacePresentationTransition::new(
            WorkspacePresentationTransitionId::new(1),
            position,
            position,
            0.0,
            AnimationTime::from_nanos(0),
            slide_curve(),
            target_workspace,
        )
    }

    fn sample(position: f64, target_workspace: WorkspaceId) -> WorkspacePresentationSample {
        let manager = WorkspaceManager::new(8).unwrap();
        fixed_transition(position, target_workspace).sample_at(
            &manager,
            AnimationTime::from_nanos(0),
            1920.0,
            1080.0,
        )
    }

    #[test]
    fn vertical_sample_stacks_workspaces_top_to_bottom() {
        let manager = WorkspaceManager::new(8).unwrap();
        let sample = fixed_transition(0.25, workspace(2)).sample_on_axis(
            &manager,
            AnimationTime::from_nanos(0),
            1920.0,
            1080.0,
            true,
        );
        assert_eq!(sample.participants.len(), 2);
        let first = &sample.participants[0];
        assert_eq!((first.translation_x, first.translation_y), (0.0, -270.0));
        assert_eq!(
            (
                first.logical_cell_clip.x,
                first.logical_cell_clip.y,
                first.logical_cell_clip.width,
                first.logical_cell_clip.height,
            ),
            (0.0, 0.0, 1920.0, 810.0)
        );
        let second = &sample.participants[1];
        assert_eq!((second.translation_x, second.translation_y), (0.0, 810.0));
        assert_eq!(second.logical_cell_clip.y, 810.0);
        assert_eq!(second.logical_cell_clip.height, 270.0);
    }

    #[test]
    fn vertical_slide_effect_selects_the_vertical_axis_and_keeps_the_wallpaper_still() {
        let mut compositor = crate::compositor::CompositorState::new(None);
        let mut configuration = crate::animation_control::AnimationConfiguration {
            enabled: true,
            slide_wallpaper: true,
            ..crate::animation_control::AnimationConfiguration::default()
        };
        configuration.overrides.insert(
            crate::animation_control::AnimationSlot::WorkspaceSwitch,
            crate::animation_control::AnimationEffect::WorkspaceSlideVertical,
        );
        compositor
            .set_animation_configuration(configuration)
            .expect("enable vertical slide");
        assert!(compositor.workspace_slide_effect_enabled());
        compositor.activate_workspace(workspace(2));
        assert!(compositor.workspace_presentation.is_vertical());
        assert!(compositor.sliding_wallpaper_roots().is_empty());
    }

    #[test]
    fn adjacent_sample_translates_each_workspace_and_clips_its_cell() {
        let sample = sample(0.25, workspace(2));

        assert_eq!(sample.position, 0.25);
        assert_eq!(sample.participants.len(), 2);
        assert_eq!(sample.participants[0].workspace, workspace(1));
        assert_eq!(sample.participants[0].translation_x, -480.0);
        assert_eq!(sample.participants[0].logical_cell_clip.x, 0.0);
        assert_eq!(sample.participants[0].logical_cell_clip.width, 1440.0);
        assert_eq!(sample.participants[1].workspace, workspace(2));
        assert_eq!(sample.participants[1].translation_x, 1440.0);
        assert_eq!(sample.participants[1].logical_cell_clip.x, 1440.0);
        assert_eq!(sample.participants[1].logical_cell_clip.width, 480.0);
    }

    #[test]
    fn reverse_sample_moves_the_outgoing_workspace_right() {
        let sample = sample(0.75, workspace(1));

        assert_eq!(sample.participants.len(), 2);
        assert_eq!(sample.participants[0].workspace, workspace(1));
        assert_eq!(sample.participants[0].translation_x, -1440.0);
        assert_eq!(sample.participants[1].workspace, workspace(2));
        assert_eq!(sample.participants[1].translation_x, 480.0);
    }

    #[test]
    fn exact_endpoint_contains_only_the_target_workspace() {
        let sample = sample(1.0, workspace(2));

        assert!(sample.mathematically_settled);
        assert_eq!(sample.participants.len(), 1);
        assert_eq!(sample.participants[0].workspace, workspace(2));
        assert_eq!(sample.participants[0].translation_x, 0.0);
        assert_eq!(sample.participants[0].logical_cell_clip.x, 0.0);
        assert_eq!(sample.participants[0].logical_cell_clip.width, 1920.0);
    }

    #[test]
    fn non_adjacent_path_exposes_only_the_adjacent_pair() {
        for (position, expected) in [
            (0.25, [workspace(1), workspace(2)]),
            (1.25, [workspace(2), workspace(3)]),
            (2.25, [workspace(3), workspace(4)]),
        ] {
            let sample = sample(position, workspace(4));
            let participants = sample
                .participants
                .iter()
                .map(|participant| participant.workspace)
                .collect::<Vec<_>>();

            assert_eq!(participants, expected);
            assert!(sample.participants.len() <= 2);
        }
    }

    #[test]
    fn frame_work_path_covers_intermediate_workspaces_but_not_off_path_workspaces() {
        let mut manager = WorkspaceManager::new(8).unwrap();
        let mut presentation = WorkspacePresentationState::default();
        let outcome = manager.activate(workspace(4));
        presentation.activate_for_switch(
            outcome,
            &manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );

        for workspace_id in 1..=4 {
            assert!(presentation.path_contains_workspace(&manager, workspace(workspace_id)));
        }
        assert!(!presentation.path_contains_workspace(&manager, workspace(5)));
        assert!(!presentation.path_contains_workspace(&manager, workspace(8)));
    }

    #[test]
    fn frame_work_visibility_keeps_only_the_active_workspace_and_transition_path() {
        let mut compositor = crate::compositor::CompositorState::default();
        let outcome = compositor.workspace_manager.activate(workspace(4));
        compositor.workspace_presentation.activate_for_switch(
            outcome,
            &compositor.workspace_manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );

        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));
        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(3)));
        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(4)));
        assert!(!compositor.regular_workspace_is_visible_for_frame_work(workspace(5)));
    }

    #[test]
    fn stationary_shell_surfaces_and_special_workspace_stay_outside_regular_slide_domain() {
        let mut compositor = crate::compositor::CompositorState::default();
        enable_workspace_slide(&mut compositor);
        let target = workspace(2);
        let outgoing_window = crate::compositor::WindowId::from_raw(811).unwrap();
        let target_window = crate::compositor::WindowId::from_raw(812).unwrap();
        let special_window = crate::compositor::WindowId::from_raw(813).unwrap();
        compositor.install_native_frame_test_scene(
            vec![
                super::super::desktop_window_tests::x11_shm_surface(
                    811,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(20, 30),
                ),
                super::super::desktop_window_tests::x11_shm_surface(
                    812,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(40, 50),
                ),
                super::super::desktop_window_tests::x11_shm_surface(
                    813,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(70, 80),
                ),
                super::super::desktop_window_tests::x11_shm_surface(
                    814,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(0, 0),
                ),
                super::super::desktop_window_tests::x11_shm_surface(
                    815,
                    320,
                    32,
                    crate::compositor::SurfacePlacement::absolute_root_at(0, 0),
                ),
            ],
            &[
                (811, outgoing_window),
                (812, target_window),
                (813, special_window),
            ],
            None,
        );
        compositor
            .desktop_windows
            .get_mut(&outgoing_window)
            .unwrap()
            .management = Some(crate::wm::WindowManagementState::new(
            WorkspaceLocation::Regular(workspace(1)),
        ));
        compositor
            .desktop_windows
            .get_mut(&target_window)
            .unwrap()
            .management = Some(crate::wm::WindowManagementState::new(
            WorkspaceLocation::Regular(target),
        ));
        let special_id = crate::wm::SpecialWorkspaceId::DEFAULT;
        compositor
            .desktop_windows
            .get_mut(&special_window)
            .unwrap()
            .management = Some(crate::wm::WindowManagementState::new(
            WorkspaceLocation::Special(special_id),
        ));
        compositor
            .workspace_manager
            .toggle_special_workspace(special_id);
        compositor.rebuild_active_scene_view();
        assert!(matches!(
            compositor.activate_workspace(target),
            WorkspaceSwitchOutcome::Changed { current, .. } if current == target
        ));

        let transition = compositor.workspace_presentation.transition().unwrap();
        let sampled_at =
            AnimationTime::from_nanos(transition.started_at.as_nanos().saturating_add(50_000_000));
        let frame_scene = compositor
            .workspace_frame_presentation_scene_at(sampled_at)
            .expect("active workspace slide creates a frame scene");
        let special_root = compositor.presentation_owner_root_for_surface(813);
        let target_root = compositor.presentation_owner_root_for_surface(812);

        let target_participant = frame_scene
            .workspace_sample
            .as_ref()
            .expect("regular slide sample")
            .participants
            .iter()
            .find(|participant| participant.workspace == target)
            .expect("target workspace participates");
        assert_ne!(target_participant.translation_x, 0.0);
        assert_eq!(
            frame_scene.workspace_by_owner_root.get(&target_root),
            Some(&target)
        );
        assert!(
            !frame_scene
                .workspace_by_owner_root
                .contains_key(&special_root)
        );
        assert!(compositor.window_is_visible_in_active_scene(special_window));
        for stationary_id in [813, 814, 815] {
            assert_eq!(
                frame_scene
                    .surfaces
                    .iter()
                    .filter(|surface| surface.surface_id == stationary_id)
                    .count(),
                1,
                "stationary surface {stationary_id} is included exactly once"
            );
        }
        // The resolved origins, not the fixture's zero-initialized legacy
        // x/y fields, are the coordinates consumed by the frame renderer.
        let origin_for = |id| {
            let index = frame_scene
                .surfaces
                .iter()
                .position(|surface| surface.surface_id == id)
                .unwrap();
            frame_scene.surface_origins[index]
        };
        assert_eq!(origin_for(813), (70, 80));
        assert_eq!(origin_for(814), (0, 0));
        assert_eq!(origin_for(815), (0, 0));
    }

    #[test]
    fn frame_presentation_includes_outgoing_workspace_without_changing_semantic_scene() {
        let mut compositor = crate::compositor::CompositorState::default();
        enable_workspace_slide(&mut compositor);
        let target = workspace(2);
        let outgoing_window = crate::compositor::WindowId::from_raw(801).unwrap();
        let target_window = crate::compositor::WindowId::from_raw(802).unwrap();
        compositor.install_native_frame_test_scene(
            vec![
                super::super::desktop_window_tests::x11_shm_surface(
                    801,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(20, 30),
                ),
                super::super::desktop_window_tests::x11_shm_surface(
                    802,
                    320,
                    200,
                    crate::compositor::SurfacePlacement::absolute_root_at(40, 50),
                ),
            ],
            &[(801, outgoing_window), (802, target_window)],
            None,
        );
        compositor
            .desktop_windows
            .get_mut(&outgoing_window)
            .expect("outgoing test window")
            .management = Some(crate::wm::WindowManagementState::new(
            WorkspaceLocation::Regular(workspace(1)),
        ));
        compositor
            .desktop_windows
            .get_mut(&target_window)
            .expect("target test window")
            .management = Some(crate::wm::WindowManagementState::new(
            WorkspaceLocation::Regular(target),
        ));
        compositor.rebuild_active_scene_view();

        assert!(matches!(
            compositor.activate_workspace(target),
            WorkspaceSwitchOutcome::Changed { current, .. } if current == target
        ));
        let transition = compositor
            .workspace_presentation
            .transition()
            .expect("workspace slide starts");
        let sampled_at =
            AnimationTime::from_nanos(transition.started_at.as_nanos().saturating_add(50_000_000));
        let frame_scene = compositor
            .workspace_frame_presentation_scene_at(sampled_at)
            .expect("active workspace slide has a frame presentation scene");

        assert_eq!(compositor.active_workspace(), target);
        assert!(!compositor.window_is_visible_in_active_scene(outgoing_window));
        assert!(
            !compositor
                .active_scene_surfaces()
                .iter()
                .any(|surface| surface.surface_id == 801)
        );
        assert!(
            frame_scene
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 801)
        );
        assert!(
            frame_scene
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 802)
        );
        let outgoing_root = compositor.presentation_owner_root_for_surface(801);
        let target_root = compositor.presentation_owner_root_for_surface(802);
        assert_eq!(
            frame_scene.workspace_by_owner_root.get(&outgoing_root),
            Some(&workspace(1))
        );
        assert_eq!(
            frame_scene.workspace_by_owner_root.get(&target_root),
            Some(&target)
        );
    }

    #[test]
    fn retarget_preserves_sampled_position_and_velocity() {
        let manager = WorkspaceManager::new(4).unwrap();
        let transition = WorkspacePresentationTransition::new(
            WorkspacePresentationTransitionId::new(1),
            0.0,
            1.0,
            0.0,
            AnimationTime::from_nanos(0),
            slide_curve(),
            workspace(2),
        );
        let at = AnimationTime::from_nanos(25_000_000);
        let sampled = transition.sample_at(&manager, at, 1920.0, 1080.0);
        let retargeted = transition.retarget(
            WorkspacePresentationTransitionId::new(2),
            workspace(3),
            2.0,
            at,
            slide_curve(),
        );

        assert_eq!(retargeted.start_position, sampled.position);
        assert_eq!(retargeted.start_velocity, sampled.velocity);
        assert_eq!(retargeted.target_position, 2.0);
    }

    #[test]
    fn reversal_retarget_preserves_sampled_position_and_velocity() {
        let manager = WorkspaceManager::new(4).unwrap();
        let transition = WorkspacePresentationTransition::new(
            WorkspacePresentationTransitionId::new(1),
            0.0,
            1.0,
            0.0,
            AnimationTime::from_nanos(0),
            slide_curve(),
            workspace(2),
        );
        let at = AnimationTime::from_nanos(25_000_000);
        let sampled = transition.sample_at(&manager, at, 1920.0, 1080.0);
        let reversed = transition.retarget(
            WorkspacePresentationTransitionId::new(2),
            workspace(1),
            0.0,
            at,
            slide_curve(),
        );

        assert_eq!(reversed.start_position, sampled.position);
        assert_eq!(reversed.start_velocity, sampled.velocity);
    }

    #[test]
    fn high_velocity_target_crossing_settles_without_overshoot() {
        let transition = WorkspacePresentationTransition::new(
            WorkspacePresentationTransitionId::new(1),
            0.6,
            1.0,
            1000.0,
            AnimationTime::from_nanos(0),
            slide_curve(),
            workspace(2),
        );
        let manager = WorkspaceManager::new(4).unwrap();
        let sample = transition.sample_at(
            &manager,
            AnimationTime::from_nanos(1_000_000),
            1920.0,
            1080.0,
        );

        assert_eq!(sample.position, 1.0);
        assert_eq!(sample.velocity, 0.0);
        assert!(sample.mathematically_settled);
    }

    #[test]
    fn presentation_signature_changes_with_position() {
        let first = sample(0.25, workspace(2));
        let second = sample(0.5, workspace(2));

        assert_ne!(first.signature, second.signature);
    }

    #[test]
    fn no_change_does_not_allocate_or_retarget_a_transition() {
        let mut manager = WorkspaceManager::new(4).unwrap();
        let mut presentation = WorkspacePresentationState::default();
        let first_outcome = manager.activate(workspace(2));
        presentation.activate_for_switch(
            first_outcome,
            &manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        let previous_transition = presentation.transition().unwrap().id;
        let next_transition_id = presentation.next_transition_id();
        let outcome = manager.activate(manager.active_workspace());

        assert_eq!(outcome, WorkspaceSwitchOutcome::NoChange);
        assert_eq!(
            presentation.activate_for_switch(
                outcome,
                &manager,
                AnimationTime::from_nanos(10),
                slide_curve(),
            ),
            None
        );
        assert_eq!(presentation.next_transition_id(), next_transition_id);
        assert_eq!(presentation.transition().unwrap().id, previous_transition);
    }

    #[test]
    fn compositor_workspace_activation_keeps_the_target_semantic_and_starts_slide() {
        let mut compositor = crate::compositor::CompositorState::default();
        enable_workspace_slide(&mut compositor);
        let target = workspace(2);

        let outcome = compositor.activate_workspace(target);

        assert_eq!(
            outcome,
            WorkspaceSwitchOutcome::Changed {
                previous: workspace(1),
                current: target,
            }
        );
        assert_eq!(compositor.active_workspace(), target);
        assert!(compositor.workspace_presentation.transition().is_some());
    }

    #[test]
    fn matching_rendered_settled_sample_retires_but_stale_sample_does_not() {
        let mut manager = WorkspaceManager::new(4).unwrap();
        let mut presentation = WorkspacePresentationState::default();
        let start = manager.active_workspace();
        let first_target = workspace(2);
        let first_outcome = manager.activate(first_target);
        presentation.activate_for_switch(
            first_outcome,
            &manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        let stale_settled_sample = presentation
            .sample_at(
                &manager,
                AnimationTime::from_nanos(10_000_000_000),
                1920.0,
                1080.0,
            )
            .unwrap();

        let second_target = workspace(3);
        let second_outcome = manager.activate(second_target);
        presentation.activate_for_switch(
            second_outcome,
            &manager,
            AnimationTime::from_nanos(20_000_000),
            slide_curve(),
        );
        let current_id = presentation.transition().unwrap().id;

        assert_ne!(current_id, stale_settled_sample.transition_id);
        assert!(!presentation.retire_if_rendered(&stale_settled_sample));
        assert_eq!(presentation.transition().unwrap().id, current_id);

        let settled_sample = presentation
            .sample_at(
                &manager,
                AnimationTime::from_nanos(10_000_000_000),
                1920.0,
                1080.0,
            )
            .unwrap();
        assert!(settled_sample.mathematically_settled);
        assert!(presentation.retire_if_rendered(&settled_sample));
        assert!(presentation.transition().is_none());
        assert_eq!(start, workspace(1));
    }

    #[test]
    fn settled_sample_from_fullscreen_retired_transition_cannot_retire_later_slide() {
        let mut manager = WorkspaceManager::new(4).unwrap();
        let mut presentation = WorkspacePresentationState::default();
        let first_outcome = manager.activate(workspace(2));
        presentation.activate_for_switch(
            first_outcome,
            &manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        let old_settled_sample = presentation
            .sample_at(
                &manager,
                AnimationTime::from_nanos(10_000_000_000),
                1920.0,
                1080.0,
            )
            .unwrap();
        assert!(presentation.clear());

        let later_outcome = manager.activate(workspace(3));
        presentation.activate_for_switch(
            later_outcome,
            &manager,
            AnimationTime::from_nanos(20_000_000),
            slide_curve(),
        );
        let later_id = presentation.transition().unwrap().id;

        assert!(!presentation.retire_if_rendered(&old_settled_sample));
        assert_eq!(presentation.transition().unwrap().id, later_id);
    }

    #[test]
    fn rendered_settled_sample_retires_and_refreshes_frame_work_visibility() {
        let mut compositor = crate::compositor::CompositorState::default();
        let target = workspace(2);
        let outcome = compositor.workspace_manager.activate(target);
        compositor.workspace_presentation.activate_for_switch(
            outcome,
            &compositor.workspace_manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        let transition = compositor.workspace_presentation.transition().unwrap();
        let settled_sample = transition.sample_at(
            &compositor.workspace_manager,
            AnimationTime::from_nanos(10_000_000_000),
            1920.0,
            1080.0,
        );

        assert!(settled_sample.mathematically_settled);
        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));
        assert!(compositor.retire_workspace_presentation_if_rendered(&settled_sample));
        assert!(!compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));
        assert!(compositor.regular_workspace_is_visible_for_frame_work(target));
    }

    #[test]
    fn disabling_global_animations_settles_workspace_slide_immediately() {
        let mut compositor = crate::compositor::CompositorState::default();
        let target = workspace(2);
        let outcome = compositor.workspace_manager.activate(target);
        compositor.workspace_presentation.activate_for_switch(
            outcome,
            &compositor.workspace_manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        assert!(compositor.workspace_presentation.transition().is_some());
        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));

        let configuration = crate::animation_control::AnimationConfiguration {
            enabled: false,
            ..crate::animation_control::AnimationConfiguration::default()
        };
        compositor
            .set_animation_configuration(configuration)
            .expect("disable global animations");

        assert_eq!(compositor.active_workspace(), target);
        assert!(compositor.workspace_presentation.transition().is_none());
        assert!(!compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));
        assert!(compositor.regular_workspace_is_visible_for_frame_work(target));
    }

    #[test]
    fn output_geometry_change_settles_workspace_slide_and_clears_frame_work() {
        let mut compositor = crate::compositor::CompositorState::default();
        let target = workspace(2);
        let outcome = compositor.workspace_manager.activate(target);
        compositor.workspace_presentation.activate_for_switch(
            outcome,
            &compositor.workspace_manager,
            AnimationTime::from_nanos(0),
            slide_curve(),
        );
        assert!(compositor.workspace_presentation.transition().is_some());
        assert!(compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));

        let output_size = compositor.output_size;
        assert!(compositor.set_output_size(output_size.width + 1, output_size.height));

        assert!(compositor.workspace_presentation.transition().is_none());
        assert!(!compositor.regular_workspace_is_visible_for_frame_work(workspace(1)));
        assert!(compositor.regular_workspace_is_visible_for_frame_work(target));
    }
}

#[cfg(test)]
mod progress_curve_reference_tests {
    use super::*;

    /// Eclipse's TyphonOverviewTrack::sample ports this spring; its test pins
    /// the same values.
    #[test]
    fn workspace_progress_curve_reference_values() {
        let start = AnimationTime::from_nanos(1_000_000_000);
        let at = |ms: u64| AnimationTime::from_nanos(1_000_000_000 + ms * 1_000_000);
        let curve = workspace_progress_curve(1.0);
        let sample = |ms| sample_slide_motion(0.0, 1.0, 0.0, start, curve, at(ms));
        assert!((sample(100).0 - REFERENCE_100MS).abs() < 1e-8);
        assert!((sample(200).0 - 0.819_076_490).abs() < 1e-8);
        assert!(!sample(100).2);
        assert_eq!(sample(2_000), (1.0, 0.0, true));
    }

    const REFERENCE_100MS: f64 = 0.487_646_583;
}
