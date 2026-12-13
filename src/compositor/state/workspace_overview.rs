//! Workspace overview (Mission Control) and App Exposé.
//!
//! Typhon owns the live windows here: it lays them out, animates them in and
//! out and handles every input event while the overview is shown. The shell
//! draws the chrome around them (backdrop, Spaces bar labels and cards,
//! highlight, window titles) from the geometry published through
//! `astrea_overview_v1`. The previews never change client geometry.

use super::workspace_presentation::sample_slide_motion;
use super::*;
use crate::animation_control::AnimationSlot;
use crate::astrea_overview::server::astrea_overview_v1;
use crate::presentation_animation::{
    PresentationClip, PresentationClipRect, PresentationGroupClip, PresentationGroupOpacity,
    PresentationGroupTransform, PresentationOpacity, PresentationRevisionId,
    PresentationTransactionId,
};
use crate::wm::{WorkspaceId, WorkspaceSwitchOutcome};
use std::num::NonZeroU64;

const LEFT_BUTTON: u32 = 0x110;
const RIGHT_BUTTON: u32 = 0x111;
/// Longest desktop name kept, in characters.
const WORKSPACE_NAME_MAX_CHARS: usize = 64;
const KEY_ESC: u32 = 1;
const KEY_ENTER: u32 = 28;
const KEY_SPACE: u32 = 57;
const KEY_KPENTER: u32 = 96;
const KEY_UP: u32 = 103;
const KEY_LEFT: u32 = 105;
const KEY_RIGHT: u32 = 106;
const KEY_DOWN: u32 = 108;

const DRAG_THRESHOLD: f64 = 6.0;
/// How much bigger a desktop card grows while it is held, picked up.
const CARD_LIFT_SCALE: f64 = 0.08;
/// Height of the collapsed Spaces bar, which shows only desktop names.
const BAR_COLLAPSED_HEIGHT: f64 = 44.0;
const BAR_TOP_PADDING: f64 = 14.0;
/// Room under an expanded card for its name.
const BAR_LABEL_SPACE: f64 = 36.0;
const CARD_GAP: f64 = 28.0;

/// How the overview's chrome animates, from the `workspace.overview` effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverviewStyle {
    None,
    Fade,
    /// The Spaces bar slides in with the windows and the shell samples the
    /// same spring every frame.
    Motion,
}

/// Room above the output the Spaces bar slides in from, past its labels.
const BAR_SLIDE_MARGIN: f64 = 40.0;

#[derive(Debug, Clone, PartialEq, Eq)]
enum OverviewMode {
    Workspaces,
    Application { app_id: Option<String>, root: u32 },
}

impl OverviewMode {
    const fn is_application(&self) -> bool {
        matches!(self, Self::Application { .. })
    }
}

/// Where the overview goes when it closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverviewExit {
    Restore,
    Window(u32),
    Workspace(WorkspaceId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverviewTarget {
    Window(u32),
    Workspace(WorkspaceId),
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverviewSpace {
    workspace: WorkspaceId,
    /// An empty desktop offered at the end of the bar, like macOS's "+".
    new: bool,
}

/// One scalar spring track in `[0, 1]`.
#[derive(Debug, Clone, Copy)]
struct OverviewMotion {
    start: f64,
    target: f64,
    velocity: f64,
    started_at: AnimationTime,
}

impl OverviewMotion {
    const fn at_rest(value: f64, at: AnimationTime) -> Self {
        Self {
            start: value,
            target: value,
            velocity: 0.0,
            started_at: at,
        }
    }

    fn sample(self, curve: AnimationCurve, at: AnimationTime) -> (f64, f64, bool) {
        let (position, velocity, settled) = sample_slide_motion(
            self.start,
            self.target,
            self.velocity,
            self.started_at,
            curve,
            at,
        );
        (position.clamp(0.0, 1.0), velocity, settled)
    }

    fn value(self, curve: AnimationCurve, at: AnimationTime) -> f64 {
        self.sample(curve, at).0
    }

    /// A position along the Spaces bar, in card slots; not bounded to 0..1.
    fn slot_sample(self, curve: AnimationCurve, at: AnimationTime) -> (f64, f64, bool) {
        sample_slide_motion(
            self.start,
            self.target,
            self.velocity,
            self.started_at,
            curve,
            at,
        )
    }

    fn slot_retarget(&mut self, target: f64, curve: AnimationCurve, at: AnimationTime) -> bool {
        if self.target == target {
            return false;
        }
        let (start, velocity, _) = self.slot_sample(curve, at);
        *self = Self {
            start,
            target,
            velocity,
            started_at: at,
        };
        true
    }

    fn retarget(&mut self, target: f64, curve: AnimationCurve, at: AnimationTime) -> bool {
        if self.target == target {
            return false;
        }
        let (start, velocity, _) = self.sample(curve, at);
        *self = Self {
            start,
            target,
            velocity,
            started_at: at,
        };
        true
    }

    /// Milliseconds until the track settles, for shell chrome that animates
    /// alongside it.
    fn remaining_ms(self, curve: AnimationCurve, at: AnimationTime) -> u32 {
        let mut elapsed_ms = 0u32;
        while elapsed_ms < 3_000 {
            let sampled = AnimationTime::from_nanos(
                at.as_nanos()
                    .saturating_add(u64::from(elapsed_ms) * 1_000_000),
            );
            if self.sample(curve, sampled).2 {
                break;
            }
            elapsed_ms += 4;
        }
        elapsed_ms
    }
}

#[derive(Debug)]
struct OverviewModeTransition {
    progress: OverviewMotion,
    windows: std::collections::BTreeMap<u32, OverviewWindowVisual>,
}

#[derive(Debug, Clone, Copy)]
struct OverviewWindowVisual {
    rect: PresentationRect,
    opacity: f64,
    clip: Option<PresentationRect>,
}

#[derive(Debug)]
pub(in crate::compositor) struct WorkspaceOverview {
    output: Option<OutputId>,
    /// The desktop the overview was opened on; its windows fill the main area.
    workspace: WorkspaceId,
    mode: OverviewMode,
    style: OverviewStyle,
    spaces: Vec<OverviewSpace>,
    /// While a card is dragged, where each card is drawn along the bar, in
    /// slots; the others slide aside to open the drop position. Empty when
    /// every card sits in its own slot.
    slots: Vec<OverviewMotion>,
    curve: AnimationCurve,
    /// 0 shows the desktop as it is, 1 the overview layout.
    open: OverviewMotion,
    /// 0 is the collapsed Spaces bar, 1 the bar with desktop thumbnails.
    bar: OverviewMotion,
    mode_transition: Option<OverviewModeTransition>,
    exit: Option<OverviewExit>,
    pressed: Option<(OverviewTarget, (f64, f64))>,
    /// The desktop card held under the pointer grows (1) and settles back (0)
    /// when let go.
    lift: OverviewMotion,
    lifted: Option<WorkspaceId>,
    highlight: Option<OverviewTarget>,
    /// One more frame is due after the tracks settle.
    settle_frame_pending: bool,
}

/// How a window takes part in the overview.
#[derive(Debug, Clone, Copy, PartialEq)]
enum OverviewRole {
    /// Laid out in the main area. A fading window's opacity follows the
    /// overview, so it fades in on entry and out on exit.
    Layout { fade: bool },
    /// The desktop being entered: grows out of its Spaces card.
    Zoom(usize),
    /// Live thumbnail inside a Spaces card.
    Card(usize),
    /// App Exposé: other apps slide outside the output with the same spring.
    Backdrop,
    /// Another output; left alone.
    Passthrough,
}

#[derive(Debug, Clone, Copy)]
struct OverviewGeometry {
    output: OutputRect,
    usable: OutputRect,
    card_width: f64,
    card_height: f64,
    cards_x: f64,
    card_y: f64,
    expanded_height: f64,
    application: bool,
}

impl OverviewGeometry {
    fn new(output: OutputRect, usable: OutputRect, spaces: usize, application: bool) -> Self {
        let aspect = output.width / output.height.max(1.0);
        let count = spaces.max(1) as f64;
        let mut card_height = (output.height * 0.115).clamp(56.0, 150.0);
        let mut card_width = card_height * aspect;
        let available = usable.width - 96.0;
        if count * card_width + (count - 1.0) * CARD_GAP > available && available > 0.0 {
            card_width = ((available - (count - 1.0) * CARD_GAP) / count).max(24.0);
            card_height = card_width / aspect.max(0.01);
        }
        let total = count * card_width + (count - 1.0) * CARD_GAP;
        Self {
            output,
            usable,
            card_width,
            card_height,
            cards_x: usable.x + (usable.width - total) / 2.0,
            card_y: usable.y + BAR_TOP_PADDING,
            expanded_height: BAR_TOP_PADDING + card_height + BAR_LABEL_SPACE,
            application,
        }
    }

    fn card(&self, index: usize) -> PresentationRect {
        self.card_at(index as f64)
    }

    /// A card drawn at a fractional slot of the bar, while cards slide.
    fn card_at(&self, slot: f64) -> PresentationRect {
        PresentationRect::new(
            self.cards_x + slot * (self.card_width + CARD_GAP),
            self.card_y,
            self.card_width,
            self.card_height,
        )
        .unwrap_or_else(|| PresentationRect::new(self.usable.x, self.usable.y, 1.0, 1.0).unwrap())
    }

    /// Hit area of a desktop name in the collapsed bar.
    fn collapsed_label(&self, index: usize) -> Option<PresentationRect> {
        let card = self.card(index);
        PresentationRect::new(card.x(), self.usable.y, card.width(), BAR_COLLAPSED_HEIGHT)
    }

    fn bar_height(&self, bar: f64) -> f64 {
        if self.application {
            return 0.0;
        }
        BAR_COLLAPSED_HEIGHT + (self.expanded_height - BAR_COLLAPSED_HEIGHT) * bar
    }

    fn window_area(&self, bar: f64) -> Option<PresentationRect> {
        let top = self.usable.y + self.bar_height(bar);
        let margin = (self.usable.width.min(self.usable.height) * 0.035).clamp(16.0, 48.0);
        let bottom = self.usable.y + self.usable.height;
        PresentationRect::new(
            self.usable.x + margin,
            top + margin * 0.5,
            self.usable.width - 2.0 * margin,
            bottom - top - 1.5 * margin,
        )
    }

    /// Maps a rectangle on the output into the given card.
    fn thumbnail(
        &self,
        card: PresentationRect,
        rect: PresentationRect,
    ) -> Option<PresentationRect> {
        let scale = card.width() / self.output.width.max(1.0);
        PresentationRect::new(
            card.x() + (rect.x() - self.output.x) * scale,
            card.y() + (rect.y() - self.output.y) * scale,
            rect.width() * scale,
            rect.height() * scale,
        )
    }

    /// How far the Spaces bar sits above its place while the overview opens:
    /// at 0 it is just out of the output.
    fn bar_slide_offset(&self, open: f64) -> f64 {
        -(1.0 - open) * (self.card_y - self.output.y + self.card_height + BAR_SLIDE_MARGIN)
    }

    fn output_rect(&self) -> Option<PresentationRect> {
        PresentationRect::new(
            self.output.x,
            self.output.y,
            self.output.width,
            self.output.height,
        )
    }
}

impl CompositorState {
    pub(in crate::compositor) fn workspace_overview_active(&self) -> bool {
        self.workspace_overview.is_some() && !self.session_lock.hides_content()
    }

    /// The overview takes every input event, except while the shell shows a
    /// modal surface over it (screenshot UI, desktop rename): an exclusive
    /// keyboard layer surface gets input as usual.
    pub(in crate::compositor) fn workspace_overview_owns_input(&self) -> bool {
        self.workspace_overview_active() && self.active_exclusive_layer_surface_id().is_none()
    }

    pub(in crate::compositor) fn workspace_overview_on_presenting_output(&self) -> bool {
        self.workspace_overview_active()
            && self.workspace_overview.as_ref().is_some_and(|overview| {
                overview.output == self.presenting_output.or(self.native_output_id)
            })
    }

    fn workspace_overview_style(&self) -> OverviewStyle {
        match self.animation_control.effective_effect(
            AnimationSlot::WorkspaceOverview,
            crate::animation_control::AnimationRuntimeCapabilities::default(),
        ) {
            crate::animation_control::AnimationEffect::OverviewMotion => OverviewStyle::Motion,
            crate::animation_control::AnimationEffect::OverviewFade => OverviewStyle::Fade,
            _ => OverviewStyle::None,
        }
    }

    fn workspace_overview_curve(&self) -> AnimationCurve {
        if self.workspace_overview_style() == OverviewStyle::None {
            return AnimationCurve::easing(
                std::time::Duration::from_nanos(1),
                crate::presentation_animation::EasingCurve::Linear,
            );
        }
        let speed = self
            .animation_control
            .configuration()
            .speed_for(AnimationSlot::WorkspaceOverview);
        super::workspace_presentation::workspace_progress_curve(speed)
    }

    fn workspace_overview_now() -> AnimationTime {
        AnimationTime::monotonic_now().unwrap_or(AnimationTime::from_nanos(0))
    }

    pub(in crate::compositor) fn pointer_allows_desktop_action(&self) -> bool {
        !self.session_lock.hides_content()
            && !self.wayland_pointer_dnd_routing_active()
            && self.implicit_pointer_grab.is_none()
            && self.topmost_popup_grab_surface_id().is_none()
            && self.active_locked_pointer_binding().is_none()
            && self.active_confined_pointer_binding().is_none()
            && self.window_interaction.is_none()
    }

    /// Opens the requested overview, or dismisses the one already open.
    pub(in crate::compositor) fn toggle_workspace_overview(&mut self, application: bool) -> bool {
        if !self.pointer_allows_desktop_action() {
            return false;
        }
        if self.dismiss_workspace_overview() {
            return true;
        }
        let mode = if application {
            let Some(root) = self.focused_root_surface_id() else {
                return false;
            };
            let Some(window) = self
                .window_id_for_surface(root)
                .and_then(|id| self.window(id))
            else {
                return false;
            };
            OverviewMode::Application {
                app_id: window.metadata.app_id.clone().filter(|id| !id.is_empty()),
                root,
            }
        } else {
            OverviewMode::Workspaces
        };

        let now = Self::workspace_overview_now();
        if self.workspace_overview.is_some() {
            // Reopen from the current presentation of the closing overview.
            let workspace = self.active_workspace();
            let spaces = self.workspace_overview_spaces(workspace, &mode);
            let curve = self.workspace_overview_curve();
            let bar_target = if mode.is_application() { 0.0 } else { 1.0 };
            let self_style = self.workspace_overview_style();
            // Reversing into the same layout needs no cross-fade: the open
            // and bar springs keep their velocity, so every window (and the
            // shell's cards) simply turns around on the same tracks.
            let same_layout = self
                .workspace_overview
                .as_ref()
                .is_some_and(|overview| overview.mode == mode && overview.workspace == workspace);
            let transition = (!same_layout).then(|| {
                let windows = self.workspace_overview_visuals_at(now);
                let mut progress = OverviewMotion::at_rest(0.0, now);
                progress.retarget(1.0, curve, now);
                OverviewModeTransition { progress, windows }
            });
            let overview = self
                .workspace_overview
                .as_mut()
                .expect("overview checked above");
            overview.bar.retarget(bar_target, curve, now);
            if transition.is_some() {
                overview.mode_transition = transition;
            }
            overview.mode = mode;
            overview.style = self_style;
            overview.workspace = workspace;
            overview.spaces = spaces;
            overview.slots.clear();
            overview.exit = None;
            overview.pressed = None;
            overview.highlight = None;
            overview.curve = curve;
            overview.open.retarget(1.0, curve, now);
            overview.settle_frame_pending = true;
            self.workspace_overview_changed();
            return true;
        }

        self.restore_desktop_reveal("workspace-overview");
        if self.workspace_presentation.clear() {
            self.refresh_frame_work_visibility();
        }
        let workspace = self.active_workspace();
        let spaces = self.workspace_overview_spaces(workspace, &mode);
        let curve = self.workspace_overview_curve();
        let bar_target = if mode.is_application() { 0.0 } else { 1.0 };
        let mut open = OverviewMotion::at_rest(0.0, now);
        open.retarget(1.0, curve, now);
        self.workspace_overview = Some(WorkspaceOverview {
            output: self.workspace_manager.focused_output(),
            workspace,
            mode,
            style: self.workspace_overview_style(),
            spaces,
            slots: Vec::new(),
            curve,
            open,
            // Mission Control shows every desktop's windows right away; App
            // Exposé has no Spaces bar.
            bar: OverviewMotion::at_rest(bar_target, now),
            mode_transition: None,
            exit: None,
            pressed: None,
            lift: OverviewMotion::at_rest(0.0, now),
            lifted: None,
            highlight: None,
            settle_frame_pending: true,
        });
        self.clear_pointer_focus();
        self.workspace_overview_changed();
        true
    }

    /// Animates the overview closed, restoring the desktop it was opened on.
    pub(in crate::compositor) fn dismiss_workspace_overview(&mut self) -> bool {
        if self
            .workspace_overview
            .as_ref()
            .is_none_or(|overview| overview.exit.is_some())
        {
            return false;
        }
        self.begin_workspace_overview_exit(OverviewExit::Restore);
        true
    }

    /// Ends the overview at once, without an animation.
    pub(in crate::compositor) fn close_workspace_overview(&mut self) -> bool {
        if self.workspace_overview.take().is_none() {
            return false;
        }
        self.refresh_frame_work_visibility();
        self.rebuild_scene_work_index();
        self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        self.refresh_pointer_focus_at_last_position();
        self.publish_workspace_overview();
        true
    }

    /// A workspace switch requested while the overview is open zooms into
    /// that desktop instead of sliding to it.
    pub(in crate::compositor) fn workspace_overview_intercepts_switch(
        &mut self,
        workspace: WorkspaceId,
    ) -> Option<WorkspaceSwitchOutcome> {
        if self
            .workspace_overview
            .as_ref()
            .is_none_or(|overview| overview.exit.is_some())
            || !self.workspace_manager.contains(workspace)
        {
            return None;
        }
        Some(self.begin_workspace_overview_exit(OverviewExit::Workspace(workspace)))
    }

    fn begin_workspace_overview_exit(&mut self, exit: OverviewExit) -> WorkspaceSwitchOutcome {
        let Some(mut overview) = self.workspace_overview.take() else {
            return WorkspaceSwitchOutcome::NoChange;
        };
        let previous = self.active_workspace();
        let exit = match exit {
            OverviewExit::Workspace(workspace) if workspace == overview.workspace => {
                OverviewExit::Restore
            }
            exit => exit,
        };
        match exit {
            OverviewExit::Restore => {}
            OverviewExit::Workspace(workspace) => {
                self.switch_workspace_leaving_special(workspace);
            }
            OverviewExit::Window(root) => {
                if let Some(workspace) = self.regular_workspace_for_presentation_owner(root)
                    && (workspace != self.active_workspace()
                        || self.workspace_manager.visible_special_workspace().is_some())
                {
                    self.switch_workspace_leaving_special(workspace);
                }
                self.activate_root_window(root);
            }
        }
        // The overview carries the windows to their desktop; no slide.
        self.workspace_presentation.clear();
        let now = Self::workspace_overview_now();
        let curve = overview.curve;
        overview.open.retarget(0.0, curve, now);
        overview.exit = Some(exit);
        overview.pressed = None;
        overview.highlight = None;
        overview.settle_frame_pending = true;
        self.workspace_overview = Some(overview);
        self.workspace_overview_changed();
        let current = self.active_workspace();
        if current == previous {
            WorkspaceSwitchOutcome::NoChange
        } else {
            WorkspaceSwitchOutcome::Changed { previous, current }
        }
    }

    /// Advances the overview's animation clock. Returns whether the output
    /// must keep repainting for it.
    pub(in crate::compositor) fn tick_workspace_overview(&mut self) -> bool {
        let now = Self::workspace_overview_now();
        let Some(overview) = self.workspace_overview.as_mut() else {
            return false;
        };
        let curve = overview.curve;
        if let Some(transition) = &overview.mode_transition {
            if !transition.progress.sample(curve, now).2 {
                overview.settle_frame_pending = true;
                return true;
            }
            overview.mode_transition = None;
            self.workspace_overview_changed();
            return true;
        }
        let open_settled = overview.open.sample(curve, now).2;
        let bar_settled = overview.bar.sample(curve, now).2;
        let slots_settled = overview
            .slots
            .iter()
            .all(|slot| slot.slot_sample(curve, now).2);
        let lift_settled = overview.lift.sample(curve, now).2;
        let lift_ended = lift_settled
            && overview.lift.target == 0.0
            && slots_settled
            && overview.lifted.take().is_some();
        if !slots_settled || !lift_settled || (lift_ended && overview.exit.is_none()) {
            // The shell draws the cards where Typhon draws their windows.
            overview.settle_frame_pending = true;
            self.publish_workspace_overview();
            return true;
        }
        if open_settled && bar_settled {
            if overview.settle_frame_pending {
                overview.settle_frame_pending = false;
                return true;
            }
            if overview.exit.is_some() {
                self.close_workspace_overview();
                return true;
            }
            return false;
        }
        overview.settle_frame_pending = true;
        true
    }

    fn workspace_overview_changed(&mut self) {
        self.refresh_frame_work_visibility();
        self.rebuild_scene_work_index();
        self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        self.publish_workspace_overview();
    }

    fn workspace_overview_spaces(
        &self,
        workspace: WorkspaceId,
        mode: &OverviewMode,
    ) -> Vec<OverviewSpace> {
        if mode.is_application() {
            return Vec::new();
        }
        let output = self.workspace_manager.workspace_output(workspace);
        let candidates = self
            .workspace_manager
            .workspaces()
            .filter(|id| self.workspace_manager.workspace_output(*id) == output)
            .collect::<Vec<_>>();
        let occupied = self.occupied_regular_workspaces();
        let mut spaces = candidates
            .iter()
            .copied()
            .filter(|id| *id == workspace || occupied.contains(id) || self.workspace_is_kept(*id))
            .map(|workspace| OverviewSpace {
                workspace,
                new: false,
            })
            .collect::<Vec<_>>();
        if let Some(empty) = candidates
            .iter()
            .copied()
            .find(|id| !spaces.iter().any(|space| space.workspace == *id))
        {
            spaces.push(OverviewSpace {
                workspace: empty,
                new: true,
            });
        }
        spaces
    }

    /// Regular workspaces holding at least one managed window.
    fn occupied_regular_workspaces(&self) -> HashSet<WorkspaceId> {
        self.window_stacking
            .iter()
            .filter_map(|&id| self.window(id))
            .filter(|window| window.is_workspace_managed())
            .filter_map(|window| {
                self.regular_workspace_for_presentation_owner(window.root_surface_id)
            })
            .collect()
    }

    /// A desktop the user left empty goes away, unless it has a name: like a
    /// macOS desktop, a named one stays until its name is cleared.
    pub(in crate::compositor) fn note_workspace_left(&mut self, workspace: WorkspaceId) {
        if self.occupied_regular_workspaces().contains(&workspace)
            || self
                .fullscreen_workspaces
                .values()
                .any(|space| space.origin == workspace)
        {
            return;
        }
        if self.kept_workspaces.remove(&workspace) {
            self.queue_workspace_publication_commands();
        }
    }

    /// Restores the desktop names saved by an earlier session.
    pub(in crate::compositor) fn load_persisted_workspace_names(&mut self) {
        self.workspace_names = crate::workspace_names::WorkspaceNamesDocument::load()
            .into_iter()
            .filter_map(|(number, name)| {
                WorkspaceId::new(number)
                    .filter(|workspace| self.workspace_manager.contains(*workspace))
                    .map(|workspace| (workspace, name))
            })
            .collect();
        if !self.workspace_names.is_empty() {
            self.queue_workspace_publication_commands();
        }
    }

    /// Saved by desktop number, not counting open fullscreen Spaces, so the
    /// names land on the same desktops in a session that has none.
    fn save_workspace_names(&self) {
        let names = self
            .workspace_names
            .iter()
            .map(|(workspace, name)| {
                let spaces_before = self
                    .fullscreen_workspaces
                    .values()
                    .filter(|space| space.dedicated < *workspace)
                    .count() as u32;
                (workspace.get() - spaces_before, name.clone())
            })
            .collect();
        if let Err(error) = crate::workspace_names::WorkspaceNamesDocument::save(names) {
            eprintln!("typhon: desktop names not saved: {error}");
        }
    }

    pub(in crate::compositor) fn workspace_name(&self, workspace: WorkspaceId) -> Option<&str> {
        self.workspace_names.get(&workspace).map(String::as_str)
    }

    pub(in crate::compositor) fn workspace_is_kept(&self, workspace: WorkspaceId) -> bool {
        self.kept_workspaces.contains(&workspace)
            || self.workspace_names.contains_key(&workspace)
            || self
                .fullscreen_workspaces
                .values()
                .any(|space| space.origin == workspace)
    }

    /// Names a desktop; an empty name restores the default one.
    pub(in crate::compositor) fn rename_workspace(&mut self, workspace: u32, name: &str) -> bool {
        let Some(workspace) = WorkspaceId::new(workspace).filter(|workspace| {
            self.workspace_manager.contains(*workspace)
                && self.fullscreen_workspace_origin(*workspace).is_none()
        }) else {
            return false;
        };
        let name = name
            .trim()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(WORKSPACE_NAME_MAX_CHARS)
            .collect::<String>();
        let changed = if name.is_empty() {
            // Back to an ordinary desktop: it goes once left empty.
            let removed = self.workspace_names.remove(&workspace).is_some();
            if removed {
                self.kept_workspaces.insert(workspace);
            }
            removed
        } else {
            self.workspace_names.insert(workspace, name.clone()) != Some(name)
        };
        if changed {
            self.save_workspace_names();
            self.queue_workspace_publication_commands();
            self.publish_workspace_overview();
        }
        changed
    }

    /// Moves the desktop `from` to the position of `to` in the Spaces bar.
    /// Positions are workspace numbers, so the desktops in between shift by
    /// one and their windows, names and kept state move with them.
    fn reorder_overview_workspace(&mut self, from: WorkspaceId, to_index: usize) -> bool {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return false;
        };
        let order = overview
            .spaces
            .iter()
            .filter(|space| !space.new)
            .map(|space| space.workspace)
            .collect::<Vec<_>>();
        let Some(from_index) = order.iter().position(|id| *id == from) else {
            return false;
        };
        let to_index = to_index.min(order.len() - 1);
        if from_index == to_index {
            return false;
        }
        let mut moved = order.clone();
        let workspace = moved.remove(from_index);
        moved.insert(to_index, workspace);
        // The contents of moved[k] end up on workspace order[k].
        let destination = moved
            .iter()
            .zip(&order)
            .filter(|(source, target)| source != target)
            .map(|(source, target)| (*source, *target))
            .collect::<HashMap<_, _>>();
        self.relocate_workspace_contents(&destination);
        self.refresh_workspace_overview_spaces();
        true
    }

    /// Moves what each desktop in `destination` holds to its target: windows,
    /// names, kept state and fullscreen Spaces. The shown desktop keeps being
    /// the shown one under its new number.
    pub(in crate::compositor) fn relocate_workspace_contents(
        &mut self,
        destination: &HashMap<WorkspaceId, WorkspaceId>,
    ) {
        if destination.is_empty() {
            return;
        }
        let desired = self
            .desktop_windows
            .iter()
            .filter_map(|(window_id, window)| {
                let source = window.management?.regular_workspace()?;
                let target = destination.get(&source)?;
                Some((*window_id, WorkspaceLocation::Regular(*target)))
            })
            .collect::<HashMap<_, _>>();
        if !desired.is_empty() {
            self.move_windows_to_locations(&desired);
        }
        let mut names = HashMap::default();
        let mut kept = Vec::new();
        for (source, target) in destination {
            if let Some(name) = self.workspace_names.remove(source) {
                names.insert(*target, name);
            }
            if self.kept_workspaces.remove(source) {
                kept.push(*target);
            }
        }
        let renamed = !names.is_empty();
        self.workspace_names.extend(names);
        self.kept_workspaces.extend(kept);
        if renamed {
            self.save_workspace_names();
        }
        for space in self.fullscreen_workspaces.values_mut() {
            if let Some(target) = destination.get(&space.origin) {
                space.origin = *target;
            }
            if let Some(target) = destination.get(&space.dedicated) {
                space.dedicated = *target;
            }
        }

        // The shown desktop keeps being the shown one wherever it moved.
        let shown = self
            .workspace_overview
            .as_ref()
            .map_or_else(|| self.active_workspace(), |overview| overview.workspace);
        if let Some(target) = destination.get(&shown).copied() {
            // Taken out so the switch is not routed through the overview.
            let overview = self.workspace_overview.take();
            let kept = self.kept_workspaces.clone();
            let names = self.workspace_names.clone();
            self.activate_workspace(target);
            self.kept_workspaces = kept;
            self.workspace_names = names;
            self.workspace_presentation.clear();
            if let Some(mut overview) = overview {
                overview.workspace = target;
                self.workspace_overview = Some(overview);
            }
        }
        self.queue_workspace_publication_commands();
    }

    fn workspace_overview_geometry(&self, overview: &WorkspaceOverview) -> OverviewGeometry {
        let location = WorkspaceLocation::Regular(overview.workspace);
        OverviewGeometry::new(
            self.output_geometry_for_location(location),
            self.usable_output_geometry_for_location(location),
            overview.spaces.len(),
            overview.mode.is_application(),
        )
    }

    fn workspace_overview_role(
        &self,
        overview: &WorkspaceOverview,
        root: u32,
    ) -> Option<OverviewRole> {
        let window = self
            .window_id_for_surface(root)
            .and_then(|id| self.window(id))?;
        if !window.is_workspace_managed() || window.state.is_minimized() {
            return None;
        }
        let workspace = self.regular_workspace_for_presentation_owner(root);
        let output = workspace.and_then(|id| self.workspace_manager.workspace_output(id));
        if workspace.is_some() && output != overview.output {
            return self
                .surface_is_visible_in_active_scene(root)
                .then_some(OverviewRole::Passthrough);
        }
        let workspace = workspace?;
        match &overview.mode {
            OverviewMode::Workspaces => {
                let entering = match overview.exit {
                    Some(OverviewExit::Workspace(target)) if target != overview.workspace => {
                        Some(target)
                    }
                    _ => None,
                };
                if workspace == overview.workspace {
                    return Some(OverviewRole::Layout {
                        fade: entering.is_some(),
                    });
                }
                let index = overview
                    .spaces
                    .iter()
                    .position(|space| space.workspace == workspace)?;
                Some(if entering == Some(workspace) {
                    OverviewRole::Zoom(index)
                } else {
                    OverviewRole::Card(index)
                })
            }
            OverviewMode::Application {
                app_id,
                root: focused,
            } => {
                let active = self.active_workspace();
                let included = root == *focused
                    || app_id
                        .as_ref()
                        .is_some_and(|id| window.metadata.app_id.as_ref() == Some(id));
                if included {
                    Some(OverviewRole::Layout {
                        fade: workspace != active,
                    })
                } else if workspace == active {
                    Some(OverviewRole::Backdrop)
                } else {
                    None
                }
            }
        }
    }

    pub(in crate::compositor) fn workspace_overview_live_preview_workspace(
        &self,
        surface: u32,
    ) -> Option<WorkspaceId> {
        let overview = self.workspace_overview.as_ref()?;
        if self.session_lock.hides_content() {
            return None;
        }
        let root = self.presentation_owner_root_for_surface(surface);
        let active = self.active_workspace();
        if self.regular_workspace_for_presentation_owner(root) == Some(active) {
            return None;
        }
        if overview
            .mode_transition
            .as_ref()
            .is_some_and(|transition| transition.windows.contains_key(&root))
        {
            return Some(active);
        }
        match self.workspace_overview_role(overview, root)? {
            OverviewRole::Passthrough | OverviewRole::Backdrop => None,
            _ => Some(active),
        }
    }

    pub(in crate::compositor) fn workspace_overview_surface_is_visible(
        &self,
        surface: u32,
    ) -> bool {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return false;
        };
        let root = self.presentation_owner_root_for_surface(surface);
        if self.window_id_for_surface(root).is_some() {
            return self.workspace_overview_role(overview, root).is_some()
                || overview
                    .mode_transition
                    .as_ref()
                    .is_some_and(|transition| transition.windows.contains_key(&root));
        }
        self.surface_is_visible_in_active_scene(surface)
    }

    /// Windows laid out in the main area, with their settled overview
    /// rectangles for the given bar state.
    fn workspace_overview_layout(
        &self,
        overview: &WorkspaceOverview,
        geometry: &OverviewGeometry,
        targets: &NativeFramePresentationTargets,
        bar: f64,
    ) -> Vec<(PresentationWindowTarget, bool, PresentationRect)> {
        let mut windows = targets
            .windows()
            .iter()
            .copied()
            .filter_map(|target| {
                match self.workspace_overview_role(overview, target.root_surface_id()) {
                    Some(OverviewRole::Layout { fade }) => Some((target, fade)),
                    _ => None,
                }
            })
            .collect::<Vec<_>>();
        windows.sort_by_key(|(target, _)| target.root_surface_id());
        let Some(area) = geometry.window_area(bar) else {
            return Vec::new();
        };
        let rects = windows
            .iter()
            .map(|(target, _)| target.canonical_rect())
            .collect::<Vec<_>>();
        windows
            .into_iter()
            .zip(spatial_layout(area, &rects))
            .map(|((target, fade), rect)| (target, fade, rect))
            .collect()
    }

    fn workspace_overview_targets(&self) -> NativeFramePresentationTargets {
        let surfaces = self
            .workspace_frame_presentation_scene_at(Self::workspace_overview_now())
            .map(|scene| scene.surfaces)
            .unwrap_or_default();
        self.native_frame_presentation_targets(&surfaces)
    }

    /// Capture the current projection before changing which windows form the
    /// layout. A fresh mode must start here, including during a rapid reversal.
    fn workspace_overview_visuals_at(
        &self,
        at: AnimationTime,
    ) -> std::collections::BTreeMap<u32, OverviewWindowVisual> {
        let targets = self.workspace_overview_targets();
        let Some(output) = self.native_output_id() else {
            return std::collections::BTreeMap::new();
        };
        let mut sample = PresentationSceneSample::empty_for_output(
            output,
            at,
            crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
        );
        self.project_workspace_overview(&mut sample, &targets, at);
        targets
            .windows()
            .iter()
            .map(|target| {
                let root = target.root_surface_id();
                let rect = sample
                    .transform_for_root(root)
                    .map_or(target.canonical_rect(), |transform| {
                        transform.presented_rect
                    });
                let opacity = sample
                    .opacities
                    .iter()
                    .find(|opacity| opacity.root_surface_id == root)
                    .map_or(1.0, |opacity| opacity.opacity.get());
                let clip = sample
                    .clips
                    .iter()
                    .find(|clip| clip.root_surface_id == root)
                    .and_then(|clip| clip.presented_clip)
                    .and_then(|rect| {
                        PresentationRect::new(rect.x(), rect.y(), rect.width(), rect.height())
                    });
                (
                    root,
                    OverviewWindowVisual {
                        rect,
                        opacity,
                        clip,
                    },
                )
            })
            .collect()
    }

    /// Settled main-area rectangles at the bar's current position.
    fn workspace_overview_window_rects(&self) -> Vec<(u32, PresentationRect)> {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return Vec::new();
        };
        let geometry = self.workspace_overview_geometry(overview);
        let bar = overview
            .bar
            .value(overview.curve, Self::workspace_overview_now());
        let targets = self.workspace_overview_targets();
        self.workspace_overview_layout(overview, &geometry, &targets, bar)
            .into_iter()
            .map(|(target, _, rect)| (target.root_surface_id(), rect))
            .collect()
    }

    pub(in crate::compositor) fn project_workspace_overview(
        &self,
        presentation: &mut PresentationSceneSample,
        targets: &NativeFramePresentationTargets,
        at: AnimationTime,
    ) {
        if !self.workspace_overview_on_presenting_output() {
            return;
        }
        let Some(overview) = self.workspace_overview.as_ref() else {
            return;
        };
        let open = overview.open.value(overview.curve, at);
        let bar = overview.bar.value(overview.curve, at);
        let geometry = self.workspace_overview_geometry(overview);
        let drag = self.workspace_overview_drag();
        let lifted_card = overview.lifted.and_then(|workspace| {
            if overview.exit.is_some() {
                return None;
            }
            let index = overview
                .spaces
                .iter()
                .position(|space| space.workspace == workspace)?;
            let mut rect = self.overview_card_rect(overview, &geometry, index, at);
            if overview.style == OverviewStyle::Motion {
                rect = PresentationRect::new(
                    rect.x(),
                    rect.y() + geometry.bar_slide_offset(open),
                    rect.width(),
                    rect.height(),
                )
                .unwrap_or(rect);
            }
            Some((index, rect))
        });

        let mut transforms = Vec::new();
        let mut opacities = Vec::new();
        let mut clips = Vec::new();
        let mut occluded_card_roots = Vec::new();
        for (target, fade, rect) in
            self.workspace_overview_layout(overview, &geometry, targets, bar)
        {
            let mut presented = lerp_rect(target.canonical_rect(), rect, open);
            if let Some((root, dx, dy)) = drag
                && root == target.root_surface_id()
                && let Some(moved) = PresentationRect::new(
                    presented.x() + dx,
                    presented.y() + dy,
                    presented.width(),
                    presented.height(),
                )
            {
                presented = moved;
            }
            transforms.push(overview_transform(target, presented));
            if fade {
                opacities.push((target, open));
            }
        }
        for target in targets.windows().iter().copied() {
            let canonical = target.canonical_rect();
            match self.workspace_overview_role(overview, target.root_surface_id()) {
                Some(OverviewRole::Card(index)) => {
                    let mut card = self.overview_card_rect(overview, &geometry, index, at);
                    // Motion slides the bar in from above; fade fades it.
                    let opacity = if overview.style == OverviewStyle::Motion {
                        card = PresentationRect::new(
                            card.x(),
                            card.y() + geometry.bar_slide_offset(open),
                            card.width(),
                            card.height(),
                        )
                        .unwrap_or(card);
                        bar
                    } else {
                        open * bar
                    };
                    if let Some(rect) = geometry.thumbnail(card, canonical) {
                        transforms.push(overview_transform(target, rect));
                        // Cards share one backdrop layer, but inactive desktop
                        // thumbnails are live surfaces above it. Remove the part
                        // of their clip covered by the raised card's wallpaper.
                        let exposed = match lifted_card {
                            Some((raised, front)) if raised != index => {
                                overview_card_exposed_strip(card, front)
                            }
                            _ => Some(card),
                        };
                        if exposed.is_none() {
                            occluded_card_roots.push(target.root_surface_id());
                        }
                        opacities.push((target, if exposed.is_some() { opacity } else { 0.0 }));
                        clips.push((target, exposed.unwrap_or(card)));
                    }
                }
                Some(OverviewRole::Zoom(index)) => {
                    let card = geometry.card(index);
                    if let Some(rect) = geometry.thumbnail(card, canonical) {
                        transforms
                            .push(overview_transform(target, lerp_rect(canonical, rect, open)));
                        if let Some(output) = geometry.output_rect() {
                            clips.push((target, lerp_rect(output, card, open)));
                        }
                    }
                }
                Some(OverviewRole::Backdrop) => {
                    let outer =
                        self.server_decoration_outer_rect(target.root_surface_id(), canonical);
                    let (x, y) = super::desktop_reveal::radial_reveal_origin(
                        (outer.x(), outer.y(), outer.width(), outer.height()),
                        geometry.output,
                        geometry.output,
                        0.0,
                    );
                    let displaced = PresentationRect::new(
                        canonical.x() + x - outer.x(),
                        canonical.y() + y - outer.y(),
                        canonical.width(),
                        canonical.height(),
                    )
                    .unwrap_or(canonical);
                    transforms.push(overview_transform(
                        target,
                        lerp_rect(canonical, displaced, open),
                    ));
                }
                _ => {}
            }
        }

        if let Some(transition) = &overview.mode_transition {
            let progress = transition.progress.value(overview.curve, at);
            for target in targets.windows().iter().copied() {
                let root = target.root_surface_id();
                let leaving = self.workspace_overview_role(overview, root).is_none();
                let mut to_rect = transforms
                    .iter()
                    .find(|transform| transform.root_surface_id == root)
                    .map_or(target.canonical_rect(), |transform| {
                        transform.presented_rect
                    });
                let mut to_clip = clips
                    .iter()
                    .find(|(window, _)| window.root_surface_id() == root)
                    .map(|(_, rect)| *rect);
                // A window that was not on screen appears where it goes
                // (e.g. inside its Spaces card) instead of flying in from
                // its desktop position.
                let from = transition
                    .windows
                    .get(&root)
                    .copied()
                    .filter(|visual| visual.opacity > 0.0)
                    .unwrap_or(OverviewWindowVisual {
                        rect: to_rect,
                        opacity: 0.0,
                        clip: to_clip,
                    });
                // A window the new mode does not show fades where it was
                // instead of travelling back to its desktop position.
                if leaving {
                    to_rect = from.rect;
                    to_clip = from.clip;
                }
                let to_opacity = if leaving {
                    0.0
                } else {
                    opacities
                        .iter()
                        .find(|(window, _)| window.root_surface_id() == root)
                        .map_or(1.0, |(_, opacity)| *opacity)
                };
                transforms.retain(|transform| transform.root_surface_id != root);
                transforms.push(overview_transform(
                    target,
                    lerp_rect(from.rect, to_rect, progress),
                ));
                opacities.retain(|(window, _)| window.root_surface_id() != root);
                opacities.push((
                    target,
                    from.opacity + (to_opacity - from.opacity) * progress,
                ));
                if (from.clip.is_some() || to_clip.is_some())
                    && let Some(output) = geometry.output_rect()
                {
                    clips.retain(|(window, _)| window.root_surface_id() != root);
                    clips.push((
                        target,
                        lerp_rect(
                            from.clip.unwrap_or(output),
                            to_clip.unwrap_or(output),
                            progress,
                        ),
                    ));
                }
            }
        }

        presentation.transforms.retain(|current| {
            !transforms
                .iter()
                .any(|transform| transform.scene_node_id == current.scene_node_id)
        });
        for clip in &mut presentation.clips {
            if let Some(transform) = transforms
                .iter()
                .find(|transform| transform.scene_node_id == clip.scene_node_id)
            {
                clip.presented_clip = clip
                    .clip
                    .rect()
                    .and_then(|rect| transform.map_clip_rect(rect));
                clip.transition = None;
            }
        }
        for (target, card) in clips {
            let Some(transform) = transforms
                .iter()
                .find(|transform| transform.scene_node_id == target.scene_node_id())
            else {
                continue;
            };
            // An explicit empty clip also masks independently opaque blur
            // composites; zero window opacity alone is not sufficient.
            let occluded = occluded_card_roots.contains(&target.root_surface_id());
            let (presented, canonical) = if occluded {
                (
                    PresentationClipRect::new(card.x(), card.y(), 0.0, 0.0).unwrap(),
                    PresentationClipRect::new(0.0, 0.0, 0.0, 0.0),
                )
            } else {
                let Some(presented) =
                    PresentationClipRect::new(card.x(), card.y(), card.width(), card.height())
                else {
                    continue;
                };
                let canonical = inverse_map_rect(transform, card).and_then(|rect| {
                    PresentationClipRect::new(rect.x(), rect.y(), rect.width(), rect.height())
                });
                (presented, canonical)
            };
            if let Some(existing) = presentation
                .clips
                .iter_mut()
                .find(|clip| clip.scene_node_id == target.scene_node_id())
            {
                existing.presented_clip = Some(
                    existing
                        .presented_clip
                        .and_then(|clip| intersect_clip(clip, presented))
                        .unwrap_or(presented),
                );
                if let Some(canonical) = canonical {
                    existing.clip = PresentationClip::Rect(
                        existing
                            .clip
                            .rect()
                            .and_then(|clip| intersect_clip(clip, canonical))
                            .unwrap_or(canonical),
                    );
                }
            } else {
                presentation
                    .clips
                    .push(PresentationGroupClip::with_scene_node(
                        target.scene_node_id(),
                        target.root_surface_id(),
                        canonical.map_or(PresentationClip::Unbounded, PresentationClip::Rect),
                        Some(presented),
                        None,
                    ));
            }
        }
        presentation
            .clips
            .sort_unstable_by_key(|clip| clip.root_surface_id);
        for (target, value) in opacities {
            let value = value.clamp(0.0, 1.0);
            if let Some(existing) = presentation
                .opacities
                .iter_mut()
                .find(|opacity| opacity.scene_node_id == target.scene_node_id())
            {
                if let Some(opacity) = PresentationOpacity::new(existing.opacity.get() * value) {
                    existing.opacity = opacity;
                }
            } else if let Some(opacity) = PresentationOpacity::new(value) {
                presentation.opacities.push(PresentationGroupOpacity {
                    scene_node_id: target.scene_node_id(),
                    root_surface_id: target.root_surface_id(),
                    opacity,
                    transition: None,
                });
            }
        }
        presentation
            .opacities
            .sort_unstable_by_key(|opacity| opacity.root_surface_id);
        presentation.transforms.extend(transforms);
    }

    fn workspace_overview_target_at(&self, x: f64, y: f64) -> OverviewTarget {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return OverviewTarget::Background;
        };
        let geometry = self.workspace_overview_geometry(overview);
        let bar = overview
            .bar
            .value(overview.curve, Self::workspace_overview_now());
        let dragged_card = self
            .workspace_overview_card_drag()
            .map(|(workspace, _)| workspace);
        for (index, space) in overview.spaces.iter().enumerate() {
            if dragged_card == Some(space.workspace) {
                continue;
            }
            let hit = if bar > 0.5 {
                Some(geometry.card(index))
            } else {
                geometry.collapsed_label(index)
            };
            if hit.is_some_and(|rect| contains(rect, x, y)) {
                return OverviewTarget::Workspace(space.workspace);
            }
        }
        // Topmost first: the layout keeps stacking order out of the hit test,
        // but laid-out windows never overlap.
        self.workspace_overview_window_rects()
            .into_iter()
            .find(|(_, rect)| contains(*rect, x, y))
            .map_or(OverviewTarget::Background, |(root, _)| {
                OverviewTarget::Window(root)
            })
    }

    fn workspace_overview_drag(&self) -> Option<(u32, f64, f64)> {
        let overview = self.workspace_overview.as_ref()?;
        if overview.exit.is_some() {
            return None;
        }
        let (OverviewTarget::Window(root), (x, y)) = overview.pressed? else {
            return None;
        };
        let dx = self.last_pointer_x - x;
        let dy = self.last_pointer_y - y;
        (dx.hypot(dy) >= DRAG_THRESHOLD).then_some((root, dx, dy))
    }

    /// A desktop card dragged along the Spaces bar, with its horizontal offset.
    fn workspace_overview_card_drag(&self) -> Option<(WorkspaceId, f64)> {
        let overview = self.workspace_overview.as_ref()?;
        if overview.exit.is_some() {
            return None;
        }
        let (OverviewTarget::Workspace(workspace), (x, y)) = overview.pressed? else {
            return None;
        };
        if overview
            .spaces
            .iter()
            .any(|space| space.workspace == workspace && space.new)
        {
            return None;
        }
        let dx = self.last_pointer_x - x;
        let dy = self.last_pointer_y - y;
        (dx.hypot(dy) >= DRAG_THRESHOLD).then_some((workspace, dx))
    }

    /// A card's rectangle, following the pointer while it is dragged.
    fn overview_card_rect(
        &self,
        overview: &WorkspaceOverview,
        geometry: &OverviewGeometry,
        index: usize,
        at: AnimationTime,
    ) -> PresentationRect {
        let card = geometry.card(index);
        let rect = match self.workspace_overview_card_drag() {
            Some((workspace, dx))
                if overview.spaces.get(index).map(|space| space.workspace) == Some(workspace) =>
            {
                PresentationRect::new(card.x() + dx, card.y(), card.width(), card.height())
                    .unwrap_or(card)
            }
            _ => match overview.slots.get(index) {
                Some(slot) if overview.slots.len() == overview.spaces.len() => {
                    let slot = slot.slot_sample(overview.curve, at).0;
                    geometry.card_at(slot)
                }
                _ => card,
            },
        };
        // A held card is picked up: it grows about its centre.
        if overview.lifted.is_none()
            || overview.spaces.get(index).map(|space| space.workspace) != overview.lifted
        {
            return rect;
        }
        let scale = 1.0 + CARD_LIFT_SCALE * overview.lift.value(overview.curve, at);
        let (width, height) = (rect.width() * scale, rect.height() * scale);
        PresentationRect::new(
            rect.x() - (width - rect.width()) / 2.0,
            rect.y() - (height - rect.height()) / 2.0,
            width,
            height,
        )
        .unwrap_or(rect)
    }

    /// Where a dragged card would land: the desktop, its drop position among
    /// the desktops (the new one excluded) and the card's own position in
    /// slots.
    fn workspace_overview_card_drop(&self) -> Option<(WorkspaceId, usize, f64)> {
        let (workspace, dx) = self.workspace_overview_card_drag()?;
        let overview = self.workspace_overview.as_ref()?;
        let geometry = self.workspace_overview_geometry(overview);
        let desktops = overview.spaces.iter().filter(|space| !space.new).count();
        let from = overview
            .spaces
            .iter()
            .position(|space| space.workspace == workspace)?;
        let slot = from as f64 + dx / (geometry.card_width + CARD_GAP).max(1.0);
        let index = slot.round().clamp(0.0, desktops.saturating_sub(1) as f64) as usize;
        Some((workspace, index, slot))
    }

    /// Slides the other cards to open the drop position under the dragged
    /// one, as the Spaces bar does on macOS.
    fn update_workspace_overview_slots(&mut self) -> bool {
        let Some((dragged, index, _)) = self.workspace_overview_card_drop() else {
            return false;
        };
        let now = Self::workspace_overview_now();
        let Some(overview) = self.workspace_overview.as_mut() else {
            return false;
        };
        let mut order = overview
            .spaces
            .iter()
            .filter(|space| !space.new && space.workspace != dragged)
            .map(|space| space.workspace)
            .collect::<Vec<_>>();
        order.insert(index.min(order.len()), dragged);
        if overview.slots.len() != overview.spaces.len() {
            overview.slots = (0..overview.spaces.len())
                .map(|slot| OverviewMotion::at_rest(slot as f64, now))
                .collect();
        }
        let curve = overview.curve;
        let mut changed = false;
        for (slot, space) in overview.slots.iter_mut().zip(&overview.spaces) {
            let Some(target) = order.iter().position(|id| *id == space.workspace) else {
                continue;
            };
            changed |= slot.slot_retarget(target as f64, curve, now);
        }
        if changed {
            overview.settle_frame_pending = true;
        }
        changed
    }

    pub(in crate::compositor) fn workspace_overview_raised_card_root(&self, root: u32) -> bool {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return false;
        };
        if overview.exit.is_some() {
            return false;
        }
        matches!(self.workspace_overview_role(overview, root),
            Some(OverviewRole::Card(index))
                if overview.spaces.get(index).is_some_and(|space| Some(space.workspace) == overview.lifted))
    }

    pub(in crate::compositor) fn workspace_overview_dragged_root(&self) -> Option<u32> {
        self.workspace_overview_drag().map(|(root, _, _)| root)
    }

    pub(in crate::compositor) fn workspace_overview_pointer_moved(&mut self) {
        if !self.workspace_overview_owns_input() {
            return;
        }
        let Some(overview) = self.workspace_overview.as_ref() else {
            return;
        };
        if overview.exit.is_some() {
            return;
        }
        let (x, y) = (self.last_pointer_x, self.last_pointer_y);
        let dragging = self.workspace_overview_drag().is_some();
        let card_dragging = self.workspace_overview_card_drag().is_some();
        let target = self.workspace_overview_target_at(x, y);
        let expand = !overview.mode.is_application();
        let dragged_card = self
            .workspace_overview_card_drag()
            .map(|(workspace, _)| workspace);
        let highlight = match target {
            // The dragged card stays highlighted while the others slide.
            _ if dragged_card.is_some() => dragged_card.map(OverviewTarget::Workspace),
            OverviewTarget::Background => None,
            OverviewTarget::Window(_) if dragging => None,
            target => Some(target),
        };
        let now = Self::workspace_overview_now();
        let overview = self
            .workspace_overview
            .as_mut()
            .expect("overview checked above");
        let curve = overview.curve;
        let bar_changed = overview
            .bar
            .retarget(if expand { 1.0 } else { 0.0 }, curve, now);
        if bar_changed {
            overview.settle_frame_pending = true;
        }
        let highlight_changed = overview.highlight != highlight;
        overview.highlight = highlight;
        let slots_changed = card_dragging && self.update_workspace_overview_slots();
        if bar_changed || dragging || card_dragging || slots_changed {
            self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        }
        if bar_changed || highlight_changed || card_dragging {
            self.publish_workspace_overview();
        }
    }

    pub(in crate::compositor) fn workspace_overview_key(
        &mut self,
        key: u32,
        pressed: bool,
    ) -> bool {
        if !pressed && self.workspace_overview_keys.remove(&key) {
            return true;
        }
        if !self.workspace_overview_owns_input() || (!pressed && self.pressed_keys.contains(&key)) {
            return false;
        }
        if !pressed {
            return true;
        }
        if !self.pressed_keys.contains(&key) {
            self.workspace_overview_keys.insert(key);
        }
        if self
            .workspace_overview
            .as_ref()
            .is_some_and(|overview| overview.exit.is_some())
        {
            return true;
        }
        match key {
            KEY_ESC => {
                self.dismiss_workspace_overview();
            }
            KEY_ENTER | KEY_KPENTER | KEY_SPACE => {
                let exit = match self
                    .workspace_overview
                    .as_ref()
                    .and_then(|overview| overview.highlight)
                {
                    Some(OverviewTarget::Window(root)) => OverviewExit::Window(root),
                    Some(OverviewTarget::Workspace(workspace)) => {
                        OverviewExit::Workspace(workspace)
                    }
                    _ => OverviewExit::Restore,
                };
                self.begin_workspace_overview_exit(exit);
            }
            KEY_LEFT | KEY_RIGHT | KEY_UP | KEY_DOWN => self.move_workspace_overview_selection(key),
            _ => {}
        }
        true
    }

    fn move_workspace_overview_selection(&mut self, key: u32) {
        let rects = self.workspace_overview_window_rects();
        if rects.is_empty() {
            return;
        }
        let center = |rect: PresentationRect| {
            (
                rect.x() + rect.width() / 2.0,
                rect.y() + rect.height() / 2.0,
            )
        };
        let current = match self
            .workspace_overview
            .as_ref()
            .and_then(|overview| overview.highlight)
        {
            Some(OverviewTarget::Window(root)) => rects.iter().find(|(id, _)| *id == root).copied(),
            _ => None,
        };
        let next = match current {
            None => {
                let focused = self.focused_root_surface_id();
                rects
                    .iter()
                    .find(|(root, _)| Some(*root) == focused)
                    .or_else(|| rects.first())
                    .map(|(root, _)| *root)
            }
            Some((root, rect)) => {
                let (cx, cy) = center(rect);
                rects
                    .iter()
                    .filter(|(candidate, _)| *candidate != root)
                    .filter_map(|(candidate, rect)| {
                        let (x, y) = center(*rect);
                        let (along, across) = match key {
                            KEY_LEFT => (cx - x, (y - cy).abs()),
                            KEY_RIGHT => (x - cx, (y - cy).abs()),
                            KEY_UP => (cy - y, (x - cx).abs()),
                            _ => (y - cy, (x - cx).abs()),
                        };
                        (along > 1.0).then_some((*candidate, along + 2.0 * across))
                    })
                    .min_by(|left, right| left.1.total_cmp(&right.1))
                    .map(|(candidate, _)| candidate)
                    .or(Some(root))
            }
        };
        if let Some(overview) = self.workspace_overview.as_mut()
            && let Some(root) = next
            && overview.highlight != Some(OverviewTarget::Window(root))
        {
            overview.highlight = Some(OverviewTarget::Window(root));
            self.publish_workspace_overview();
        }
    }

    pub(in crate::compositor) fn workspace_overview_button(
        &mut self,
        button: u32,
        pressed: bool,
    ) -> bool {
        if !pressed && !self.workspace_overview_owns_input() {
            return self.workspace_overview_buttons.remove(&button);
        }
        if !self.workspace_overview_owns_input() {
            return false;
        }
        if pressed {
            self.workspace_overview_buttons.insert(button);
        } else if !self.workspace_overview_buttons.remove(&button) {
            return true;
        }
        if self
            .workspace_overview
            .as_ref()
            .is_some_and(|overview| overview.exit.is_some())
        {
            return true;
        }
        if button == RIGHT_BUTTON && pressed {
            self.open_workspace_overview_menu();
            return true;
        }
        if button != LEFT_BUTTON {
            return true;
        }

        let pointer = (self.last_pointer_x, self.last_pointer_y);
        let target = self.workspace_overview_target_at(pointer.0, pointer.1);
        let card_drag = self.workspace_overview_card_drag();
        let card_drop = self.workspace_overview_card_drop();
        let dragged = self.workspace_overview_drag().is_some() || card_drag.is_some();
        let Some(overview) = self.workspace_overview.as_mut() else {
            return true;
        };
        if pressed {
            overview.pressed = Some((target, pointer));
            // Holding a desktop card picks it up.
            if let OverviewTarget::Workspace(workspace) = target
                && !overview
                    .spaces
                    .iter()
                    .any(|space| space.workspace == workspace && space.new)
            {
                let (curve, now) = (overview.curve, Self::workspace_overview_now());
                overview.lifted = Some(workspace);
                overview.lift.retarget(1.0, curve, now);
                overview.settle_frame_pending = true;
                self.workspace_overview_changed();
            }
            return true;
        }
        let (curve, now) = (overview.curve, Self::workspace_overview_now());
        let lowered = overview.lift.retarget(0.0, curve, now);
        if lowered {
            overview.settle_frame_pending = true;
        }
        match (overview.pressed.take(), target) {
            (Some((OverviewTarget::Window(root), _)), OverviewTarget::Workspace(workspace))
                if dragged =>
            {
                if let Some(window_id) = self.window_id_for_surface(root)
                    && self.move_window_family_to_workspace(window_id, workspace)
                {
                    self.refresh_workspace_overview_spaces();
                }
            }
            (Some((OverviewTarget::Workspace(_), _)), _) if card_drop.is_some() => {
                let (from, index, slot) = card_drop.expect("checked by the guard");
                self.reorder_overview_workspace(from, index);
                // The card glides from under the pointer into its slot.
                let now = Self::workspace_overview_now();
                if let Some(overview) = self.workspace_overview.as_mut() {
                    let curve = overview.curve;
                    overview.slots = (0..overview.spaces.len())
                        .map(|slot| OverviewMotion::at_rest(slot as f64, now))
                        .collect();
                    if let Some(dropped) = overview.slots.get_mut(index) {
                        *dropped = OverviewMotion::at_rest(slot, now);
                        dropped.slot_retarget(index as f64, curve, now);
                    }
                    // The card settles back down under its new number.
                    overview.lifted = overview.spaces.get(index).map(|space| space.workspace);
                    overview.settle_frame_pending = true;
                }
                self.workspace_overview_changed();
            }
            (Some((OverviewTarget::Workspace(workspace), _)), OverviewTarget::Workspace(end))
                if workspace == end
                    && !dragged
                    && overview
                        .spaces
                        .iter()
                        .any(|space| space.workspace == workspace && space.new) =>
            {
                // "+" adds a desktop and stays in Mission Control.
                self.kept_workspaces.insert(workspace);
                self.queue_workspace_publication_commands();
                self.refresh_workspace_overview_spaces();
            }
            (Some((start, _)), end) if start == end && !dragged => {
                let exit = match end {
                    OverviewTarget::Window(root) => OverviewExit::Window(root),
                    OverviewTarget::Workspace(workspace) => OverviewExit::Workspace(workspace),
                    OverviewTarget::Background => OverviewExit::Restore,
                };
                self.begin_workspace_overview_exit(exit);
                return true;
            }
            _ => {}
        }
        if dragged {
            self.workspace_overview_pointer_moved();
            self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        }
        if lowered {
            self.workspace_overview_changed();
        }
        true
    }

    /// A secondary click on a desktop card asks the shell for its menu.
    fn open_workspace_overview_menu(&mut self) {
        let (x, y) = (self.last_pointer_x, self.last_pointer_y);
        let OverviewTarget::Workspace(workspace) = self.workspace_overview_target_at(x, y) else {
            return;
        };
        let Some(overview) = self.workspace_overview.as_ref() else {
            return;
        };
        if overview
            .spaces
            .iter()
            .any(|space| space.workspace == workspace && space.new)
        {
            return;
        }
        let geometry = self.workspace_overview_geometry(overview);
        let local_x = (x - geometry.output.x).round() as i32;
        let local_y = (y - geometry.output.y).round() as i32;
        if let Some(overview) = self.workspace_overview.as_mut() {
            overview.pressed = None;
        }
        for observer in &self.workspace_overview_observers {
            observer.menu(workspace.get(), local_x, local_y);
        }
    }

    fn refresh_workspace_overview_spaces(&mut self) {
        let Some((workspace, mode)) = self
            .workspace_overview
            .as_ref()
            .map(|overview| (overview.workspace, overview.mode.clone()))
        else {
            return;
        };
        let spaces = self.workspace_overview_spaces(workspace, &mode);
        if let Some(overview) = self.workspace_overview.as_mut() {
            overview.spaces = spaces;
            overview.slots.clear();
        }
        self.workspace_overview_changed();
    }

    pub(in crate::compositor) fn add_workspace_overview_observer(
        &mut self,
        observer: astrea_overview_v1::AstreaOverviewV1,
    ) {
        self.send_workspace_overview_state(&observer);
        self.workspace_overview_observers.push(observer);
    }

    pub(in crate::compositor) fn remove_workspace_overview_observer(
        &mut self,
        observer: &astrea_overview_v1::AstreaOverviewV1,
    ) {
        self.workspace_overview_observers
            .retain(|current| current != observer);
    }

    fn publish_workspace_overview(&mut self) {
        self.workspace_overview_observers
            .retain(|observer| observer.is_alive());
        if self.workspace_overview_observers.is_empty() {
            return;
        }
        let observers = std::mem::take(&mut self.workspace_overview_observers);
        for observer in &observers {
            self.send_workspace_overview_state(observer);
        }
        self.workspace_overview_observers = observers;
    }

    fn send_workspace_overview_state(&self, observer: &astrea_overview_v1::AstreaOverviewV1) {
        let Some(overview) = self
            .workspace_overview
            .as_ref()
            .filter(|_| !self.session_lock.hides_content())
        else {
            observer.state(
                astrea_overview_v1::Mode::None,
                astrea_overview_v1::Style::None,
                astrea_overview_v1::Phase::Hidden,
                0,
                0,
                0,
                0,
                0,
            );
            observer.done();
            return;
        };
        let now = Self::workspace_overview_now();
        let geometry = self.workspace_overview_geometry(overview);
        let origin = (geometry.output.x, geometry.output.y);
        let local = |rect: PresentationRect| {
            (
                (rect.x() - origin.0).round() as i32,
                (rect.y() - origin.1).round() as i32,
                rect.width().round() as i32,
                rect.height().round() as i32,
            )
        };
        let closing = overview.exit.is_some();
        observer.state(
            if overview.mode.is_application() {
                astrea_overview_v1::Mode::Application
            } else {
                astrea_overview_v1::Mode::Workspaces
            },
            match overview.style {
                OverviewStyle::None => astrea_overview_v1::Style::None,
                OverviewStyle::Fade => astrea_overview_v1::Style::Fade,
                OverviewStyle::Motion => astrea_overview_v1::Style::Motion,
            },
            if closing {
                astrea_overview_v1::Phase::Closing
            } else {
                astrea_overview_v1::Phase::Opening
            },
            overview.open.remaining_ms(overview.curve, now),
            geometry.output.x.round() as i32,
            geometry.output.y.round() as i32,
            geometry.output.width.round() as i32,
            geometry.output.height.round() as i32,
        );
        send_overview_track(
            observer,
            astrea_overview_v1::Track::Open,
            overview.open,
            overview.curve,
        );
        send_overview_track(
            observer,
            astrea_overview_v1::Track::Bar,
            overview.bar,
            overview.curve,
        );
        let expanded = overview.bar.target > 0.5;
        observer.bar(
            u32::from(expanded),
            overview.bar.remaining_ms(overview.curve, now),
            geometry.bar_height(overview.bar.target).round() as i32,
        );
        for (index, space) in overview.spaces.iter().enumerate() {
            let mut flags = astrea_overview_v1::SpaceFlags::empty();
            if space.workspace == overview.workspace {
                flags |= astrea_overview_v1::SpaceFlags::Active;
            }
            if overview.highlight == Some(OverviewTarget::Workspace(space.workspace)) {
                flags |= astrea_overview_v1::SpaceFlags::Highlighted;
            }
            if space.new {
                flags |= astrea_overview_v1::SpaceFlags::New;
            }
            if overview.lifted == Some(space.workspace) && !closing {
                flags |= astrea_overview_v1::SpaceFlags::Lifted;
            }
            // A fullscreen Space is labelled with its app, like on macOS.
            let fullscreen_window = self
                .fullscreen_workspaces
                .iter()
                .find(|(_, fullscreen)| fullscreen.dedicated == space.workspace)
                .map(|(window_id, _)| *window_id);
            if fullscreen_window.is_some() {
                flags |= astrea_overview_v1::SpaceFlags::Fullscreen;
            }
            let (x, y, width, height) =
                local(self.overview_card_rect(overview, &geometry, index, now));
            observer.space(
                space.workspace.get(),
                fullscreen_window.map_or_else(
                    || {
                        self.workspace_name(space.workspace)
                            .unwrap_or_default()
                            .to_string()
                    },
                    |window_id| window_id.get().to_string(),
                ),
                x,
                y,
                width,
                height,
                flags,
            );
        }
        if !closing {
            let targets = self.workspace_overview_targets();
            for (target, _, rect) in
                self.workspace_overview_layout(overview, &geometry, &targets, overview.bar.target)
            {
                let root = target.root_surface_id();
                let Some(window_id) = self.window_id_for_surface(root) else {
                    continue;
                };
                let mut flags = astrea_overview_v1::WindowFlags::empty();
                if overview.highlight == Some(OverviewTarget::Window(root)) {
                    flags |= astrea_overview_v1::WindowFlags::Highlighted;
                }
                let (x, y, width, height) = local(rect);
                let (source_x, source_y, source_width, source_height) =
                    local(target.canonical_rect());
                observer.window(
                    window_id.get().to_string(),
                    x,
                    y,
                    width,
                    height,
                    flags,
                    source_x,
                    source_y,
                    source_width,
                    source_height,
                );
            }
        }
        observer.done();
    }
}

/// Publishes a track's spring so the shell samples the same motion.
fn send_overview_track(
    observer: &astrea_overview_v1::AstreaOverviewV1,
    track: astrea_overview_v1::Track,
    motion: OverviewMotion,
    curve: AnimationCurve,
) {
    let micro = |value: f64| {
        (value * 1e6)
            .round()
            .clamp(i32::MIN as f64, i32::MAX as f64) as i32
    };
    let milli = |value: f64| (value * 1e3).round().clamp(0.0, u32::MAX as f64) as u32;
    let unsigned_micro = |value: f64| (value * 1e6).round().clamp(0.0, u32::MAX as f64) as u32;
    let (stiffness, damping, displacement_epsilon, velocity_epsilon) = match curve {
        AnimationCurve::Spring(spec) => (
            spec.stiffness(),
            spec.damping(),
            spec.displacement_epsilon(),
            spec.velocity_epsilon(),
        ),
        // No spring: the shell shows the target at once.
        AnimationCurve::Easing { .. } => (0.0, 0.0, 0.0, 0.0),
    };
    let started_at = motion.started_at.as_nanos();
    observer.track(
        track,
        micro(motion.start),
        micro(motion.target),
        micro(motion.velocity),
        (started_at >> 32) as u32,
        started_at as u32,
        milli(stiffness),
        milli(damping),
        unsigned_micro(displacement_epsilon),
        unsigned_micro(velocity_epsilon),
    );
}

fn overview_transform(
    target: PresentationWindowTarget,
    presented: PresentationRect,
) -> PresentationGroupTransform {
    PresentationGroupTransform::with_scene_node(
        target.scene_node_id(),
        target.root_surface_id(),
        PresentationTransactionId::new(NonZeroU64::MAX),
        PresentationRevisionId::new(NonZeroU64::MAX),
        target.canonical_rect(),
        presented,
        false,
    )
}

fn lerp_rect(from: PresentationRect, to: PresentationRect, t: f64) -> PresentationRect {
    let lerp = |a: f64, b: f64| a + (b - a) * t;
    PresentationRect::new(
        lerp(from.x(), to.x()),
        lerp(from.y(), to.y()),
        lerp(from.width(), to.width()).max(1.0),
        lerp(from.height(), to.height()).max(1.0),
    )
    .unwrap_or(from)
}

/// Maps a presented rectangle back into the window's canonical space.
fn inverse_map_rect(
    transform: &PresentationGroupTransform,
    rect: PresentationRect,
) -> Option<PresentationRect> {
    let canonical = transform.canonical_rect;
    let presented = transform.presented_rect;
    let sx = presented.width() / canonical.width();
    let sy = presented.height() / canonical.height();
    if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
        return None;
    }
    PresentationRect::new(
        canonical.x() + (rect.x() - presented.x()) / sx,
        canonical.y() + (rect.y() - presented.y()) / sy,
        rect.width() / sx,
        rect.height() / sy,
    )
}

fn intersect_clip(
    left: PresentationClipRect,
    right: PresentationClipRect,
) -> Option<PresentationClipRect> {
    let x1 = left.x().max(right.x());
    let y1 = left.y().max(right.y());
    let x2 = (left.x() + left.width()).min(right.x() + right.width());
    let y2 = (left.y() + left.height()).min(right.y() + right.height());
    PresentationClipRect::new(x1, y1, (x2 - x1).max(0.0), (y2 - y1).max(0.0))
}

// Cards slide horizontally, and the picked-up card is at least as tall
// and wide as its neighbours. The visible remainder is a single side strip.
fn overview_card_exposed_strip(
    card: PresentationRect,
    front: PresentationRect,
) -> Option<PresentationRect> {
    let right = card.x() + card.width();
    let front_right = front.x() + front.width();
    if front_right <= card.x()
        || front.x() >= right
        || front.y() >= card.y() + card.height()
        || front.y() + front.height() <= card.y()
    {
        return Some(card);
    }
    if card.x() + card.width() / 2.0 < front.x() + front.width() / 2.0 {
        PresentationRect::new(
            card.x(),
            card.y(),
            front.x().min(right) - card.x(),
            card.height(),
        )
    } else {
        let left = front_right.max(card.x());
        PresentationRect::new(left, card.y(), right - left, card.height())
    }
}

fn contains(rect: PresentationRect, x: f64, y: f64) -> bool {
    x >= rect.x() && x < rect.x() + rect.width() && y >= rect.y() && y < rect.y() + rect.height()
}

/// Lays windows out the way Mission Control does: they keep their relative
/// positions (rows follow their vertical order, each row their horizontal
/// order), keep their relative sizes and are never enlarged.
fn spatial_layout(area: PresentationRect, windows: &[PresentationRect]) -> Vec<PresentationRect> {
    let count = windows.len();
    if count == 0 {
        return Vec::new();
    }
    let gap = (area.width().min(area.height()) * 0.03).clamp(12.0, 32.0);
    let center_y = |rect: &PresentationRect| rect.y() + rect.height() / 2.0;
    let center_x = |rect: &PresentationRect| rect.x() + rect.width() / 2.0;
    let mut vertical = (0..count).collect::<Vec<_>>();
    vertical.sort_by(|&left, &right| {
        center_y(&windows[left])
            .total_cmp(&center_y(&windows[right]))
            .then(center_x(&windows[left]).total_cmp(&center_x(&windows[right])))
            .then(left.cmp(&right))
    });

    let mut best: Option<(f64, Vec<Vec<usize>>, f64)> = None;
    for row_count in 1..=count {
        for mut rows in [
            balanced_rows(windows, &vertical, row_count),
            clustered_rows(windows, &vertical, row_count),
        ]
        .into_iter()
        .flatten()
        {
            for row in &mut rows {
                row.sort_by(|&left, &right| {
                    center_x(&windows[left])
                        .total_cmp(&center_x(&windows[right]))
                        .then(left.cmp(&right))
                });
            }
            let Some(scale) = rows_scale(area, windows, &rows, gap) else {
                continue;
            };
            // Prefer fewer rows when the windows are equally large either way.
            let score = scale * (1.0 - 0.02 * (row_count as f64 - 1.0));
            if best
                .as_ref()
                .is_none_or(|(best_score, _, _)| score > *best_score + 1e-9)
            {
                best = Some((score, rows, scale));
            }
        }
    }
    let Some((_, rows, scale)) = best else {
        return windows.to_vec();
    };

    let mut placed = vec![None; count];
    let row_heights = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|&index| windows[index].height() * scale)
                .fold(0.0, f64::max)
        })
        .collect::<Vec<_>>();
    let content_height = row_heights.iter().sum::<f64>() + gap * (rows.len() as f64 - 1.0);
    let mut y = area.y() + (area.height() - content_height) / 2.0;
    for (row, row_height) in rows.iter().zip(&row_heights) {
        let row_width = row
            .iter()
            .map(|&index| windows[index].width() * scale)
            .sum::<f64>()
            + gap * (row.len() as f64 - 1.0);
        let mut x = area.x() + (area.width() - row_width) / 2.0;
        for &index in row {
            let width = windows[index].width() * scale;
            let height = windows[index].height() * scale;
            placed[index] =
                PresentationRect::new(x, y + (row_height - height) / 2.0, width, height);
            x += width + gap;
        }
        y += row_height + gap;
    }
    placed
        .into_iter()
        .zip(windows)
        .map(|(rect, window)| rect.unwrap_or(*window))
        .collect()
}

/// Splits the windows, in vertical order, into rows of about equal width.
fn balanced_rows(
    windows: &[PresentationRect],
    vertical: &[usize],
    row_count: usize,
) -> Option<Vec<Vec<usize>>> {
    let count = vertical.len();
    let ideal = windows.iter().map(|rect| rect.width()).sum::<f64>() / row_count as f64;
    let mut rows = vec![Vec::new()];
    let mut width = 0.0;
    for (position, &index) in vertical.iter().enumerate() {
        let remaining_windows = count - position;
        let remaining_rows = row_count - rows.len();
        let row = rows.last_mut().expect("rows start non-empty");
        if !row.is_empty()
            && remaining_rows > 0
            && (width + windows[index].width() / 2.0 > ideal || remaining_windows <= remaining_rows)
        {
            rows.push(vec![index]);
            width = windows[index].width();
        } else {
            row.push(index);
            width += windows[index].width();
        }
    }
    (rows.len() == row_count).then_some(rows)
}

/// Splits the windows at the largest vertical gaps between their centres,
/// so windows side by side on the desktop stay side by side.
fn clustered_rows(
    windows: &[PresentationRect],
    vertical: &[usize],
    row_count: usize,
) -> Option<Vec<Vec<usize>>> {
    if row_count < 2 {
        return None;
    }
    let center_y = |index: usize| windows[index].y() + windows[index].height() / 2.0;
    let mut gaps = vertical
        .windows(2)
        .enumerate()
        .map(|(position, pair)| (position + 1, center_y(pair[1]) - center_y(pair[0])))
        .filter(|(_, gap)| *gap > 1.0)
        .collect::<Vec<_>>();
    if gaps.len() < row_count - 1 {
        return None;
    }
    gaps.sort_by(|left, right| right.1.total_cmp(&left.1).then(left.0.cmp(&right.0)));
    let mut cuts = gaps[..row_count - 1]
        .iter()
        .map(|(position, _)| *position)
        .collect::<Vec<_>>();
    cuts.sort_unstable();
    let mut rows = Vec::with_capacity(row_count);
    let mut start = 0;
    for cut in cuts.into_iter().chain([vertical.len()]) {
        rows.push(vertical[start..cut].to_vec());
        start = cut;
    }
    Some(rows)
}

fn rows_scale(
    area: PresentationRect,
    windows: &[PresentationRect],
    rows: &[Vec<usize>],
    gap: f64,
) -> Option<f64> {
    let scale_x = rows
        .iter()
        .map(|row| {
            let width = row.iter().map(|&index| windows[index].width()).sum::<f64>();
            (area.width() - gap * (row.len() as f64 - 1.0)) / width
        })
        .fold(f64::INFINITY, f64::min);
    let heights = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|&index| windows[index].height())
                .fold(0.0, f64::max)
        })
        .sum::<f64>();
    let scale_y = (area.height() - gap * (rows.len() as f64 - 1.0)) / heights;
    let scale = scale_x.min(scale_y).min(1.0);
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::WindowManagementState;

    fn workspace(value: u32) -> WorkspaceId {
        WorkspaceId::new(value).unwrap()
    }

    fn overview_fixture() -> CompositorState {
        overview_fixture_with(&[301, 302])
    }

    fn overview_fixture_with(roots: &[u32]) -> CompositorState {
        let mut state = CompositorState::default();
        state.set_output_size(1440, 900);
        let roots = roots.to_vec();
        let windows = roots
            .iter()
            .map(|&root| (root, WindowId::from_raw(u64::from(root)).unwrap()))
            .collect::<Vec<_>>();
        state.install_native_frame_test_scene(
            roots
                .into_iter()
                .map(|root| {
                    super::super::desktop_window_tests::x11_shm_surface(
                        root,
                        640,
                        400,
                        SurfacePlacement::absolute_root_at(100, 100),
                    )
                })
                .collect(),
            &windows,
            None,
        );
        for (_, id) in windows {
            state.desktop_windows.get_mut(&id).unwrap().management = Some(
                WindowManagementState::new(WorkspaceLocation::Regular(workspace(1))),
            );
        }
        state.rebuild_active_scene_view();
        state
    }

    fn window_rect(state: &CompositorState, root: u32) -> PresentationRect {
        state
            .workspace_overview_window_rects()
            .into_iter()
            .find(|(id, _)| *id == root)
            .unwrap()
            .1
    }

    fn center(rect: PresentationRect) -> (f64, f64) {
        (
            rect.x() + rect.width() / 2.0,
            rect.y() + rect.height() / 2.0,
        )
    }

    fn finish_animation(state: &mut CompositorState) {
        let overview = state.workspace_overview.as_mut().unwrap();
        let settled = AnimationTime::from_nanos(0);
        overview.open = OverviewMotion::at_rest(overview.open.target, settled);
        overview.bar = OverviewMotion::at_rest(overview.bar.target, settled);
        overview.settle_frame_pending = false;
    }

    fn card(state: &CompositorState, index: usize) -> PresentationRect {
        let overview = state.workspace_overview.as_ref().unwrap();
        state.workspace_overview_geometry(overview).card(index)
    }

    #[test]
    fn reopening_into_mission_control_keeps_windows_at_their_current_rectangles() {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        state.focused_window_id = state.window_id_for_surface(301);
        assert!(state.toggle_workspace_overview(true));
        finish_animation(&mut state);
        assert!(state.dismiss_workspace_overview());
        state.workspace_overview.as_mut().unwrap().open =
            OverviewMotion::at_rest(0.5, AnimationTime::from_nanos(0));
        let targets = state.workspace_overview_targets();
        let sample = |state: &CompositorState, at| {
            let mut sample = PresentationSceneSample::empty_for_output(
                OutputId::from_raw(1).unwrap(),
                at,
                crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
            );
            state.project_workspace_overview(&mut sample, &targets, at);
            sample
        };
        let before = sample(&state, AnimationTime::from_nanos(0));
        assert!(state.toggle_workspace_overview(false));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert!(matches!(overview.curve, AnimationCurve::Spring(_)));
        let started = overview.bar.started_at;
        let after = sample(&state, started);
        assert_eq!(
            after.transform_for_root(301).unwrap().presented_rect,
            before.transform_for_root(301).unwrap().presented_rect,
            "reopening into Mission Control must start at the visible overview rectangle",
        );
        let later = sample(
            &state,
            AnimationTime::from_nanos(started.as_nanos() + 100_000_000),
        );
        let settled = sample(
            &state,
            AnimationTime::from_nanos(started.as_nanos() + 3_000_000_000),
        );
        assert_ne!(
            later.transform_for_root(301).unwrap().presented_rect,
            after.transform_for_root(301).unwrap().presented_rect
        );
        assert_ne!(
            later.transform_for_root(301).unwrap().presented_rect,
            settled.transform_for_root(301).unwrap().presented_rect
        );
        let opacity = |sample: &PresentationSceneSample| {
            sample
                .opacities
                .iter()
                .find(|opacity| opacity.root_surface_id == 302)
                .map_or(1.0, |opacity| opacity.opacity.get())
        };
        assert_eq!(opacity(&after), opacity(&before));
        assert_eq!(opacity(&later), 1.0);
        assert_eq!(opacity(&settled), 1.0);
    }

    fn project(
        state: &CompositorState,
        targets: &NativeFramePresentationTargets,
        at: AnimationTime,
    ) -> PresentationSceneSample {
        let mut sample = PresentationSceneSample::empty_for_output(
            OutputId::from_raw(1).unwrap(),
            at,
            crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
        );
        state.project_workspace_overview(&mut sample, targets, at);
        sample
    }

    fn opacity_of(sample: &PresentationSceneSample, root: u32) -> f64 {
        sample
            .opacities
            .iter()
            .find(|opacity| opacity.root_surface_id == root)
            .map_or(1.0, |opacity| opacity.opacity.get())
    }

    /// Fixture with 302 on desktop 2, the given overview open and then
    /// halfway closed.
    fn halfway_closed_overview(application: bool) -> CompositorState {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        state.focused_window_id = state.window_id_for_surface(301);
        let other = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(other, workspace(2)));
        assert!(state.toggle_workspace_overview(application));
        finish_animation(&mut state);
        assert!(state.dismiss_workspace_overview());
        state.workspace_overview.as_mut().unwrap().open =
            OverviewMotion::at_rest(0.5, AnimationTime::from_nanos(0));
        state
    }

    #[test]
    fn reopening_mission_control_while_it_closes_keeps_thumbnails_on_their_cards() {
        let mut state = halfway_closed_overview(false);
        assert!(state.toggle_workspace_overview(false));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, None);
        assert!(!overview.mode.is_application());
        assert!(
            overview.mode_transition.is_none(),
            "the same layout turns around on the open spring the shell samples too"
        );
    }

    #[test]
    fn app_expose_from_closing_mission_control_fades_card_windows_in_place() {
        let mut state = halfway_closed_overview(false);
        let targets = state.workspace_overview_targets();
        let at = AnimationTime::from_nanos(0);
        let before = project(&state, &targets, at);
        let card_rect = before.transform_for_root(302).unwrap().presented_rect;
        assert!(state.toggle_workspace_overview(true));
        let started = state
            .workspace_overview
            .as_ref()
            .unwrap()
            .mode_transition
            .as_ref()
            .expect("a different mode blends from the visible overview")
            .progress
            .started_at;
        let later = project(
            &state,
            &targets,
            AnimationTime::from_nanos(started.as_nanos() + 100_000_000),
        );
        assert_eq!(
            later.transform_for_root(302).unwrap().presented_rect,
            card_rect,
            "a card window App Exposé does not show must not fly to its desktop position"
        );
        assert!(opacity_of(&later, 302) < opacity_of(&before, 302));
        let settled = project(
            &state,
            &targets,
            AnimationTime::from_nanos(started.as_nanos() + 3_000_000_000),
        );
        assert_eq!(opacity_of(&settled, 302), 0.0);
    }

    #[test]
    fn mission_control_from_closing_app_expose_grows_card_windows_in_their_cards() {
        let mut state = halfway_closed_overview(true);
        assert!(state.toggle_workspace_overview(false));
        let targets = state.workspace_overview_targets();
        let started = state
            .workspace_overview
            .as_ref()
            .unwrap()
            .mode_transition
            .as_ref()
            .expect("a different mode blends from the visible overview")
            .progress
            .started_at;
        for offset in [0, 100_000_000] {
            let at = AnimationTime::from_nanos(started.as_nanos() + offset);
            let blended = project(&state, &targets, at);
            let transition = state
                .workspace_overview
                .as_mut()
                .unwrap()
                .mode_transition
                .take();
            let plain = project(&state, &targets, at);
            state.workspace_overview.as_mut().unwrap().mode_transition = transition;
            assert_eq!(
                blended.transform_for_root(302).unwrap().presented_rect,
                plain.transform_for_root(302).unwrap().presented_rect,
                "a window that was hidden appears on its card, not at its desktop position"
            );
            if offset == 0 {
                assert_eq!(opacity_of(&blended, 302), 0.0);
            }
        }
    }

    #[test]
    fn application_overview_moves_other_apps_without_fading() {
        for from_overview in [false] {
            let mut state = overview_fixture();
            let output = state.ensure_native_output_id().unwrap();
            state.focused_window_id = state.window_id_for_surface(301);
            if from_overview {
                assert!(state.toggle_workspace_overview(false));
                finish_animation(&mut state);
            }
            assert!(state.toggle_workspace_overview(true));
            let overview = state.workspace_overview.as_ref().unwrap();
            let started = overview
                .mode_transition
                .as_ref()
                .map_or(overview.open.started_at, |transition| {
                    transition.progress.started_at
                });
            let targets = state.workspace_overview_targets();
            let canonical = targets
                .windows()
                .iter()
                .find(|window| window.root_surface_id() == 302)
                .unwrap()
                .canonical_rect();
            let sample = |state: &CompositorState, at| {
                let mut sample = PresentationSceneSample::empty_for_output(
                    output,
                    at,
                    crate::presentation_animation::PresentationSampleTimeSource::MonotonicFallback,
                );
                state.project_workspace_overview(&mut sample, &targets, at);
                sample
            };
            let moving = sample(
                &state,
                AnimationTime::from_nanos(started.as_nanos() + 100_000_000),
            );
            assert_eq!(
                moving.opacity_for_root(302),
                PresentationOpacity::OPAQUE,
                "other apps must move away instead of fading"
            );
            assert_ne!(
                moving.transform_for_root(302).unwrap().presented_rect,
                canonical
            );
            let settled = sample(
                &state,
                AnimationTime::from_nanos(started.as_nanos() + 3_000_000_000),
            );
            let rect = settled.transform_for_root(302).unwrap().presented_rect;
            assert!(
                rect.x() + rect.width() <= 0.0
                    || rect.x() >= 1440.0
                    || rect.y() + rect.height() <= 0.0
                    || rect.y() >= 900.0
            );
            finish_animation(&mut state);
            state.workspace_overview.as_mut().unwrap().mode_transition = None;
            state.dismiss_workspace_overview();
            let closing = state.workspace_overview.as_ref().unwrap().open.started_at;
            let restored = sample(
                &state,
                AnimationTime::from_nanos(closing.as_nanos() + 3_000_000_000),
            );
            assert_eq!(restored.opacity_for_root(302), PresentationOpacity::OPAQUE);
            assert_eq!(
                restored.transform_for_root(302).unwrap().presented_rect,
                canonical
            );
        }
    }

    #[test]
    fn application_toggle_closes_an_open_mission_control() {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        state.focused_window_id = state.window_id_for_surface(301);
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        assert!(state.toggle_workspace_overview(true));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, Some(OverviewExit::Restore));
        assert!(overview.mode_transition.is_none());
        assert!(!overview.mode.is_application());
    }

    #[test]
    fn workspace_toggle_closes_app_expose_without_showing_other_workspaces() {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        state.focused_window_id = state.window_id_for_surface(301);
        let other = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(other, workspace(2)));

        assert!(state.toggle_workspace_overview(true));
        finish_animation(&mut state);
        assert!(state.workspace_overview_surface_is_visible(301));
        assert!(!state.workspace_overview_surface_is_visible(302));

        assert!(state.toggle_workspace_overview(false));
        assert!(!state.workspace_overview_surface_is_visible(302));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, Some(OverviewExit::Restore));
        assert!(overview.mode.is_application());
        assert_eq!(state.active_workspace(), workspace(1));
        assert_eq!(
            state.regular_workspace_for_presentation_owner(302),
            Some(workspace(2))
        );

        finish_animation(&mut state);
        state.tick_workspace_overview();
        assert!(!state.workspace_overview_active());
    }

    #[test]
    fn application_overview_opens_and_closes_with_the_workspace_spring() {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        state.focused_window_id = state.window_id_for_surface(301);
        assert!(state.toggle_workspace_overview(true));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(
            overview.curve,
            super::super::workspace_presentation::workspace_progress_curve(1.0)
        );
        let sample = overview.open.sample(
            overview.curve,
            AnimationTime::from_nanos(overview.open.started_at.as_nanos() + 100_000_000),
        );
        assert!(sample.0 > 0.0 && sample.0 < 1.0);
        assert!(sample.1 > 0.0);
        finish_animation(&mut state);
        state.dismiss_workspace_overview();
        let overview = state.workspace_overview.as_ref().unwrap();
        let sample = overview.open.sample(
            overview.curve,
            AnimationTime::from_nanos(overview.open.started_at.as_nanos() + 100_000_000),
        );
        assert!(sample.0 > 0.0 && sample.0 < 1.0);
        assert!(sample.1 < 0.0);
    }

    #[test]
    fn workspace_overview_lists_occupied_desktops_and_one_new_desktop() {
        let mut state = overview_fixture();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(3)));
        assert!(state.toggle_workspace_overview(false));
        let spaces = &state.workspace_overview.as_ref().unwrap().spaces;
        assert_eq!(
            spaces
                .iter()
                .map(|space| (space.workspace.get(), space.new))
                .collect::<Vec<_>>(),
            [(1, false), (3, false), (2, true)]
        );
    }

    #[test]
    fn workspace_overview_opens_with_the_spaces_bar_expanded() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        assert_eq!(state.workspace_overview.as_ref().unwrap().bar.target, 1.0);
        // The pointer leaving the bar does not collapse it.
        finish_animation(&mut state);
        state.send_pointer_motion(400.0, 700.0);
        assert_eq!(state.workspace_overview.as_ref().unwrap().bar.target, 1.0);
    }

    #[test]
    fn workspace_overview_drag_moves_window_family_and_keeps_overview_open() {
        let mut state = overview_fixture();
        let original = state.current_root_window_geometry(301).unwrap();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let (x, y) = center(window_rect(&state, 301));
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);

        // The new desktop card in the Spaces bar is a drop target.
        let (x, y) = center(card(&state, 1));
        state.send_pointer_motion(x, y);
        assert_eq!(state.workspace_overview_dragged_root(), Some(301));
        assert_eq!(state.workspace_overview.as_ref().unwrap().bar.target, 1.0);
        finish_animation(&mut state);
        state.send_pointer_button(LEFT_BUTTON, false);

        assert!(state.workspace_overview_active());
        assert_eq!(state.active_workspace(), workspace(1));
        assert_eq!(
            state.regular_workspace_for_presentation_owner(301),
            Some(workspace(2))
        );
        assert_eq!(state.current_root_window_geometry(301), Some(original));
        let spaces = &state.workspace_overview.as_ref().unwrap().spaces;
        assert_eq!(
            spaces.iter().map(|space| space.new).collect::<Vec<_>>(),
            [false, false, true]
        );
    }

    #[test]
    fn workspace_overview_card_click_zooms_into_the_desktop_then_ends() {
        let mut state = overview_fixture();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(2)));
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let (x, y) = center(card(&state, 1));
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);
        state.send_pointer_button(LEFT_BUTTON, false);
        assert_eq!(state.active_workspace(), workspace(2));
        assert!(state.workspace_presentation.transition().is_none());
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, Some(OverviewExit::Workspace(workspace(2))));
        assert_eq!(
            state.workspace_overview_role(overview, 301),
            Some(OverviewRole::Layout { fade: true })
        );

        finish_animation(&mut state);
        assert!(state.tick_workspace_overview());
        assert!(!state.workspace_overview_active());
    }

    fn click(state: &mut CompositorState, (x, y): (f64, f64)) {
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);
        state.send_pointer_button(LEFT_BUTTON, false);
    }

    fn listed(state: &CompositorState) -> Vec<(u32, bool)> {
        state
            .workspace_overview
            .as_ref()
            .unwrap()
            .spaces
            .iter()
            .map(|space| (space.workspace.get(), space.new))
            .collect()
    }

    #[test]
    fn workspace_overview_new_desktop_is_added_in_place_and_kept_until_left_empty() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        assert_eq!(listed(&state), [(1, false), (2, true)]);

        let plus = center(card(&state, 1));
        click(&mut state, plus);
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(
            overview.exit, None,
            "adding a desktop stays in Mission Control"
        );
        assert_eq!(state.active_workspace(), workspace(1));
        assert_eq!(listed(&state), [(1, false), (2, false), (3, true)]);

        // Still there after the overview closes and reopens.
        assert!(state.close_workspace_overview());
        assert!(state.toggle_workspace_overview(false));
        assert_eq!(listed(&state), [(1, false), (2, false), (3, true)]);
        assert!(state.close_workspace_overview());

        // Entering it and leaving it empty removes it.
        state.activate_workspace(workspace(2));
        state.workspace_presentation.clear();
        assert!(state.workspace_is_kept(workspace(2)));
        state.activate_workspace(workspace(1));
        state.workspace_presentation.clear();
        assert!(!state.workspace_is_kept(workspace(2)));
        assert!(state.toggle_workspace_overview(false));
        assert_eq!(listed(&state), [(1, false), (2, true)]);
    }

    #[test]
    fn named_desktop_stays_while_empty_until_its_name_is_cleared() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let plus = center(card(&state, 1));
        click(&mut state, plus);
        assert!(state.rename_workspace(2, "Music"));
        assert!(state.close_workspace_overview());

        // Entering the named desktop and leaving it empty keeps it.
        state.activate_workspace(workspace(2));
        state.workspace_presentation.clear();
        state.activate_workspace(workspace(1));
        state.workspace_presentation.clear();
        assert!(state.workspace_is_kept(workspace(2)));
        assert_eq!(state.workspace_name(workspace(2)), Some("Music"));
        assert!(state.toggle_workspace_overview(false));
        assert_eq!(listed(&state), [(1, false), (2, false), (3, true)]);
        assert!(state.close_workspace_overview());

        // Without its name it is an ordinary desktop again.
        assert!(state.rename_workspace(2, ""));
        state.activate_workspace(workspace(2));
        state.workspace_presentation.clear();
        state.activate_workspace(workspace(1));
        state.workspace_presentation.clear();
        assert!(!state.workspace_is_kept(workspace(2)));
    }

    #[test]
    fn holding_a_desktop_card_lifts_it_and_letting_go_settles_it() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let plus = center(card(&state, 1));
        click(&mut state, plus);
        let rest = card(&state, 0);
        let drawn = |state: &CompositorState| {
            let overview = state.workspace_overview.as_ref().unwrap();
            let geometry = state.workspace_overview_geometry(overview);
            state.overview_card_rect(
                overview,
                &geometry,
                0,
                AnimationTime::from_nanos(u64::MAX / 2),
            )
        };

        let (x, y) = center(rest);
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);
        let held = drawn(&state);
        assert!(held.width() > rest.width() && held.height() > rest.height());
        assert!(
            (held.x() + held.width() / 2.0 - x).abs() < 0.5,
            "grows about its centre"
        );

        state.send_pointer_button(LEFT_BUTTON, false);
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.lift.target, 0.0);
        assert!((drawn(&state).width() - rest.width()).abs() < 0.5);
    }

    #[test]
    fn fullscreen_space_opens_after_its_desktop_and_closes_back() {
        // 303 stays behind on desktop 1, so fullscreen opens a Space.
        let mut state = overview_fixture_with(&[301, 302, 303]);
        let first = state.window_id_for_surface(301).unwrap();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(2)));
        assert!(state.rename_workspace(2, "Music"));
        let location = |state: &CompositorState, root: u32| {
            state.regular_workspace_for_presentation_owner(root)
        };

        // Like macOS, the Space goes right after desktop 1 and the desktops
        // after it move up by one with their names.
        state.enter_fullscreen_workspace(first);
        assert_eq!(location(&state, 301), Some(workspace(2)));
        assert_eq!(location(&state, 302), Some(workspace(3)));
        assert_eq!(state.workspace_name(workspace(3)), Some("Music"));
        assert_eq!(state.workspace_name(workspace(2)), None);
        assert_eq!(state.active_workspace(), workspace(2));
        assert_eq!(
            state.fullscreen_workspace_origin(workspace(2)),
            Some(workspace(1))
        );
        assert!(
            !state.rename_workspace(2, "Movie"),
            "a fullscreen Space is not renamed"
        );

        // Leaving it closes the gap: the desktops get their numbers back.
        state.leave_fullscreen_workspace(first);
        assert_eq!(location(&state, 301), Some(workspace(1)));
        assert_eq!(location(&state, 302), Some(workspace(2)));
        assert_eq!(state.workspace_name(workspace(2)), Some("Music"));
        assert_eq!(state.active_workspace(), workspace(1));
        assert!(state.fullscreen_workspaces.is_empty());

        // A Space closing in the background keeps the shown desktop shown.
        state.enter_fullscreen_workspace(first);
        state.activate_workspace(workspace(3));
        state.leave_fullscreen_workspace(first);
        assert_eq!(location(&state, 301), Some(workspace(1)));
        assert_eq!(location(&state, 302), Some(workspace(2)));
        assert_eq!(state.active_workspace(), workspace(2));
        assert_eq!(state.workspace_name(workspace(2)), Some("Music"));
    }

    #[test]
    fn fullscreen_space_slides_with_carried_window_in_both_directions() {
        let mut state = overview_fixture_with(&[301, 302, 303]);
        let owner = state.window_id_for_surface(301).unwrap();
        let next_desktop = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(next_desktop, workspace(2)));

        state.enter_fullscreen_workspace(owner);
        let sample_scene = |state: &CompositorState| {
            let transition = state
                .workspace_presentation
                .transition()
                .expect("fullscreen slide");
            state
                .workspace_frame_presentation_scene_at(AnimationTime::from_nanos(
                    transition.started_at.as_nanos().saturating_add(50_000_000),
                ))
                .expect("animated workspace frame")
        };
        let incoming = sample_scene(&state);
        assert!(state.workspace_presentation.carries(301));
        assert!(!incoming.workspace_by_owner_root.contains_key(&301));
        assert_eq!(
            incoming.workspace_by_owner_root.get(&303),
            Some(&workspace(1))
        );
        assert!(
            incoming
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 301)
        );
        assert!(
            incoming
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 303)
        );
        assert!(
            !incoming
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 302)
        );

        // Finish entry so the exit starts at the dedicated workspace.
        let settled = state
            .workspace_presentation
            .sample_at(
                &state.workspace_manager,
                AnimationTime::from_nanos(u64::MAX),
                1440.0,
                900.0,
            )
            .unwrap();
        assert!(state.retire_workspace_presentation_if_rendered(&settled));

        state.leave_fullscreen_workspace(owner);
        let outgoing = sample_scene(&state);
        assert!(state.workspace_presentation.carries(301));
        assert!(!outgoing.workspace_by_owner_root.contains_key(&301));
        assert_eq!(
            outgoing.workspace_by_owner_root.get(&303),
            Some(&workspace(1))
        );
        assert!(
            outgoing
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 301)
        );
        assert!(
            !outgoing
                .surfaces
                .iter()
                .any(|surface| surface.surface_id == 302)
        );
        assert_eq!(
            state.regular_workspace_for_presentation_owner(302),
            Some(workspace(2))
        );
        let settled = state
            .workspace_presentation
            .sample_at(
                &state.workspace_manager,
                AnimationTime::from_nanos(u64::MAX),
                1440.0,
                900.0,
            )
            .unwrap();
        assert!(state.retire_workspace_presentation_if_rendered(&settled));
        assert!(!state.workspace_presentation.carries(301));
        assert_eq!(state.active_workspace(), workspace(1));
    }

    #[test]
    fn fullscreen_space_reentry_retargets_its_exit_slide_without_snapping() {
        let mut state = overview_fixture_with(&[301, 302]);
        let owner = state.window_id_for_surface(301).unwrap();
        state.enter_fullscreen_workspace(owner);
        let settled = state
            .workspace_presentation
            .sample_at(
                &state.workspace_manager,
                AnimationTime::from_nanos(u64::MAX),
                1440.0,
                900.0,
            )
            .unwrap();
        assert!(state.retire_workspace_presentation_if_rendered(&settled));

        state.leave_fullscreen_workspace(owner);
        let exit = *state
            .workspace_presentation
            .transition()
            .expect("exit slide");
        // Give the exit a deterministic nonzero elapsed interval without sleep.
        let now = AnimationTime::monotonic_now().unwrap();
        let mut earlier = exit;
        earlier.started_at = AnimationTime::from_nanos(now.as_nanos().saturating_sub(60_000_000));
        // Test via the real policy and retarget path; set the old clock through
        // a test-only helper on the workspace presentation state.
        state
            .workspace_presentation
            .set_transition_started_at_for_test(earlier.started_at);
        state.prepare_workspace_presentation_for_fullscreen_entry(301);
        assert_eq!(
            state.workspace_presentation.transition().unwrap().id,
            exit.id
        );
        state.enter_fullscreen_workspace(owner);
        let reversed = state.workspace_presentation.transition().unwrap();
        let expected =
            earlier.sample_at(&state.workspace_manager, reversed.started_at, 1440.0, 900.0);
        assert_ne!(reversed.id, exit.id);
        assert_eq!(reversed.target_workspace, workspace(2));
        assert_eq!(reversed.start_position, expected.position);
        assert_eq!(reversed.start_velocity, expected.velocity);
        assert!(state.workspace_presentation.carries(301));
    }

    #[test]
    fn fullscreen_window_alone_on_its_desktop_stays_there() {
        let mut state = overview_fixture();
        let first = state.window_id_for_surface(301).unwrap();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(2)));

        state.enter_fullscreen_workspace(first);
        assert!(state.fullscreen_workspaces.is_empty());
        assert_eq!(
            state.regular_workspace_for_presentation_owner(301),
            Some(workspace(1))
        );
        assert_eq!(
            state.regular_workspace_for_presentation_owner(302),
            Some(workspace(2))
        );
        assert_eq!(state.active_workspace(), workspace(1));
    }

    #[test]
    fn fullscreen_space_takes_the_next_number_and_super_shift_n_leaves_it() {
        // 303 stays behind on desktop 1, so fullscreen opens a Space.
        let mut state = overview_fixture_with(&[301, 302, 303]);
        let first = state.window_id_for_surface(301).unwrap();
        let sober = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(sober, workspace(2)));
        let location = |state: &CompositorState, root: u32| {
            state.regular_workspace_for_presentation_owner(root)
        };

        // Desktop 1's fullscreen Space becomes workspace 2 for Super+2; the
        // old desktop 2 is now Super+3.
        state.enter_fullscreen_workspace(first);
        assert_eq!(location(&state, 301), Some(workspace(2)));
        assert_eq!(location(&state, 302), Some(workspace(3)));
        assert!(state.switch_workspace_leaving_special(workspace(1)));
        assert!(state.switch_workspace_leaving_special(workspace(2)));
        assert_eq!(state.active_workspace(), workspace(2));

        // Super+Shift+3 on the fullscreen window brings it, still fullscreen,
        // to the desktop after its Space; the Space closes and that desktop
        // gets number 2 back.
        state.focused_window_id = Some(first);
        assert!(state.move_focused_window_to_workspace(workspace(3)));
        assert!(state.fullscreen_workspaces.is_empty());
        assert_eq!(location(&state, 301), Some(workspace(2)));
        assert_eq!(location(&state, 302), Some(workspace(2)));
        assert_eq!(state.active_workspace(), workspace(2));
    }

    #[test]
    fn workspace_overview_raised_card_occludes_neighbour_thumbnails() {
        let card = PresentationRect::new(100.0, 40.0, 160.0, 100.0).unwrap();
        let front = |x| PresentationRect::new(x, 35.0, 176.0, 110.0).unwrap();
        assert_eq!(
            overview_card_exposed_strip(card, front(200.0)),
            PresentationRect::new(100.0, 40.0, 100.0, 100.0)
        );
        assert_eq!(
            overview_card_exposed_strip(card, front(0.0)),
            PresentationRect::new(176.0, 40.0, 84.0, 100.0)
        );
        assert_eq!(overview_card_exposed_strip(card, front(92.0)), None);
        assert_eq!(overview_card_exposed_strip(card, front(270.0)), Some(card));
    }

    #[test]
    fn workspace_overview_covered_thumbnail_has_empty_clip_for_blur() {
        let mut state = overview_fixture();
        state.ensure_native_output_id().unwrap();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(2)));
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let from = center(card(&state, 0));
        let to = center(card(&state, 1));
        let at = AnimationTime::from_nanos(0);
        let overview = state.workspace_overview.as_mut().unwrap();
        overview.pressed = Some((OverviewTarget::Workspace(workspace(1)), from));
        overview.lifted = Some(workspace(1));
        overview.lift = OverviewMotion::at_rest(1.0, at);
        state.last_pointer_x = to.0;
        state.last_pointer_y = to.1;
        let sample = project(&state, &state.workspace_overview_targets(), at);
        assert_eq!(opacity_of(&sample, 302), 0.0);
        let clip = sample
            .clips
            .iter()
            .find(|clip| clip.root_surface_id == 302)
            .unwrap();
        assert!(clip.presented_clip.unwrap().is_empty());
        assert!(clip.clip.rect().unwrap().is_empty());
    }

    #[test]
    fn workspace_overview_card_drag_reorders_desktops_with_their_windows_and_names() {
        let mut state = overview_fixture();
        let second = state.window_id_for_surface(302).unwrap();
        assert!(state.move_window_family_to_workspace(second, workspace(2)));
        assert!(state.rename_workspace(2, "  Music  "));
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        assert_eq!(listed(&state), [(1, false), (2, false), (3, true)]);

        // Drag "Music" (desktop 2) onto desktop 1.
        let (x, y) = center(card(&state, 1));
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);
        let (x, y) = center(card(&state, 0));
        state.send_pointer_motion(x, y);
        // Desktop 1 slides aside to open the drop position.
        let slots = |state: &CompositorState| {
            state
                .workspace_overview
                .as_ref()
                .unwrap()
                .slots
                .iter()
                .map(|slot| slot.target)
                .collect::<Vec<_>>()
        };
        assert_eq!(slots(&state), [1.0, 0.0, 2.0]);
        state.send_pointer_button(LEFT_BUTTON, false);

        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, None);
        // The dropped card glides into its slot from under the pointer.
        assert_eq!(slots(&state), [0.0, 1.0, 2.0]);
        let location = |state: &CompositorState, root: u32| {
            state.regular_workspace_for_presentation_owner(root)
        };
        assert_eq!(location(&state, 302), Some(workspace(1)));
        assert_eq!(location(&state, 301), Some(workspace(2)));
        assert_eq!(state.workspace_name(workspace(1)), Some("Music"));
        assert_eq!(state.workspace_name(workspace(2)), None);
        // The desktop Mission Control was opened on stays the shown one.
        assert_eq!(state.active_workspace(), workspace(2));
        assert_eq!(overview.workspace, workspace(2));
        assert!(state.workspace_presentation.transition().is_none());
    }

    #[test]
    fn workspace_overview_rename_trims_limits_and_resets() {
        let mut state = overview_fixture();
        assert!(state.rename_workspace(1, "  Work\n "));
        assert_eq!(state.workspace_name(workspace(1)), Some("Work"));
        assert!(!state.rename_workspace(1, "Work"));
        assert!(state.rename_workspace(1, &"x".repeat(200)));
        assert_eq!(
            state.workspace_name(workspace(1)).unwrap().chars().count(),
            64
        );
        assert!(state.rename_workspace(1, "   "));
        assert_eq!(state.workspace_name(workspace(1)), None);
        assert!(!state.rename_workspace(999, "Nope"));
    }

    #[test]
    fn workspace_overview_right_click_on_a_card_keeps_the_overview_open() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let (x, y) = center(card(&state, 0));
        state.send_pointer_motion(x, y);
        state.send_pointer_button(RIGHT_BUTTON, true);
        state.send_pointer_button(RIGHT_BUTTON, false);
        assert_eq!(state.workspace_overview.as_ref().unwrap().exit, None);
    }

    #[test]
    fn workspace_overview_motion_slides_the_spaces_bar_in_from_above_the_output() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        let overview = state.workspace_overview.as_ref().unwrap();
        let geometry = state.workspace_overview_geometry(overview);
        let card = geometry.card(0);
        let closed = card.y() + geometry.bar_slide_offset(0.0);
        assert_eq!(closed + card.height(), geometry.output.y - BAR_SLIDE_MARGIN);
        assert_eq!(geometry.bar_slide_offset(1.0), 0.0);
        assert!(geometry.bar_slide_offset(0.5) < 0.0);
    }

    #[test]
    fn workspace_overview_escape_animates_closed_and_consumes_releases() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let rect = window_rect(&state, 301);
        state.send_pointer_motion(rect.x() + 10.0, rect.y() + 10.0);
        state.send_pointer_button(LEFT_BUTTON, true);
        assert!(state.workspace_overview_key(KEY_ESC, true));
        let overview = state.workspace_overview.as_ref().unwrap();
        assert_eq!(overview.exit, Some(OverviewExit::Restore));
        assert_eq!(overview.open.target, 0.0);
        assert!(state.workspace_overview_key(KEY_ESC, false));
        assert!(state.workspace_overview_button(LEFT_BUTTON, false));
        assert_eq!(
            state.regular_workspace_for_presentation_owner(301),
            Some(workspace(1))
        );
        finish_animation(&mut state);
        assert!(state.tick_workspace_overview());
        assert!(!state.workspace_overview_active());
    }

    #[test]
    fn workspace_overview_window_click_focuses_it() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let (x, y) = center(window_rect(&state, 302));
        state.send_pointer_motion(x, y);
        assert_eq!(
            state.workspace_overview.as_ref().unwrap().highlight,
            Some(OverviewTarget::Window(302))
        );
        state.send_pointer_button(LEFT_BUTTON, true);
        state.send_pointer_button(LEFT_BUTTON, false);
        assert_eq!(
            state.workspace_overview.as_ref().unwrap().exit,
            Some(OverviewExit::Window(302))
        );
    }

    #[test]
    fn workspace_overview_arrow_keys_select_windows_spatially() {
        let mut state = overview_fixture();
        state.focused_window_id = state.window_id_for_surface(301);
        assert!(state.toggle_workspace_overview(false));
        finish_animation(&mut state);
        let left = window_rect(&state, 301);
        let right = window_rect(&state, 302);
        let (first, second) = if left.x() < right.x() {
            (301, 302)
        } else {
            (302, 301)
        };
        state.workspace_overview_key(KEY_RIGHT, true);
        state.workspace_overview_key(KEY_RIGHT, false);
        assert_eq!(
            state.workspace_overview.as_ref().unwrap().highlight,
            Some(OverviewTarget::Window(301))
        );
        state.workspace_overview.as_mut().unwrap().highlight = Some(OverviewTarget::Window(first));
        state.workspace_overview_key(KEY_RIGHT, true);
        assert_eq!(
            state.workspace_overview.as_ref().unwrap().highlight,
            Some(OverviewTarget::Window(second))
        );
    }

    #[test]
    fn workspace_overview_application_includes_matching_windows_on_hidden_workspaces() {
        let mut state = overview_fixture();
        let first = state.window_id_for_surface(301).unwrap();
        let second = state.window_id_for_surface(302).unwrap();
        state.focused_window_id = Some(first);
        assert!(state.move_window_family_to_workspace(second, workspace(2)));
        state
            .desktop_windows
            .get_mut(&first)
            .unwrap()
            .metadata
            .app_id = Some("org.typhon.App".into());
        state
            .desktop_windows
            .get_mut(&second)
            .unwrap()
            .metadata
            .app_id = Some("org.typhon.App".into());

        assert!(state.toggle_workspace_overview(true));
        // App Exposé has no Spaces bar.
        assert_eq!(state.workspace_overview.as_ref().unwrap().bar.target, 0.0);
        let scene = state
            .workspace_frame_presentation_scene_at(AnimationTime::from_nanos(0))
            .unwrap();
        assert_eq!(
            scene
                .surfaces
                .iter()
                .map(|surface| surface.surface_id)
                .collect::<Vec<_>>(),
            [301, 302]
        );
        assert_eq!(
            state.workspace_overview_live_preview_workspace(302),
            Some(workspace(1))
        );

        state
            .desktop_windows
            .get_mut(&second)
            .unwrap()
            .metadata
            .app_id = Some("org.typhon.Other".into());
        assert!(!state.workspace_overview_surface_is_visible(302));
        assert_eq!(state.workspace_overview_live_preview_workspace(302), None);
    }

    #[test]
    fn workspace_overview_preserves_client_release_for_a_key_held_on_entry() {
        let mut state = overview_fixture();
        let key = 30;
        state.pressed_keys.insert(key);
        assert!(state.toggle_workspace_overview(false));
        assert!(state.workspace_overview_key(key, true));
        assert!(!state.workspace_overview_key(key, false));
    }

    #[test]
    fn spatial_layout_keeps_relative_positions_and_never_enlarges() {
        let area = PresentationRect::new(0.0, 100.0, 1400.0, 700.0).unwrap();
        let left = PresentationRect::new(0.0, 0.0, 600.0, 400.0).unwrap();
        let right = PresentationRect::new(800.0, 0.0, 600.0, 400.0).unwrap();
        let below = PresentationRect::new(300.0, 500.0, 500.0, 300.0).unwrap();
        let placed = spatial_layout(area, &[right, left, below]);
        assert_eq!(placed.len(), 3);
        assert!(placed[1].x() + placed[1].width() <= placed[0].x());
        assert!(placed[0].y() + placed[0].height() <= placed[2].y());
        for (placed, window) in placed.iter().zip([right, left, below]) {
            assert!(placed.width() <= window.width() + 1e-6);
            assert!(
                (placed.width() / placed.height() - window.width() / window.height()).abs() < 1e-6
            );
            assert!(placed.x() >= area.x() - 1e-6);
            assert!(placed.x() + placed.width() <= area.x() + area.width() + 1e-6);
            assert!(placed.y() >= area.y() - 1e-6);
            assert!(placed.y() + placed.height() <= area.y() + area.height() + 1e-6);
        }
    }

    #[test]
    fn spatial_layout_separates_identical_maximized_windows() {
        let area = PresentationRect::new(0.0, 0.0, 1400.0, 800.0).unwrap();
        let maximized = PresentationRect::new(0.0, 0.0, 1440.0, 900.0).unwrap();
        let placed = spatial_layout(area, &[maximized; 4]);
        for (index, rect) in placed.iter().enumerate() {
            for other in &placed[index + 1..] {
                let overlap_x =
                    rect.x() < other.x() + other.width() && other.x() < rect.x() + rect.width();
                let overlap_y =
                    rect.y() < other.y() + other.height() && other.y() < rect.y() + rect.height();
                assert!(!(overlap_x && overlap_y));
            }
        }
        // Four equal windows arrange as a 2 × 2 grid.
        assert!((placed[0].y() - placed[1].y()).abs() < 1e-6);
        assert!(placed[2].y() > placed[0].y());
    }
}
