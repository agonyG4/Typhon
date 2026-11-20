//! Frame-local workspace overview. The previews never change client geometry.

use super::*;
use crate::compositor::decoration::types::DecorationRect;
use crate::presentation_animation::{
    PresentationGroupTransform, PresentationRevisionId, PresentationTransactionId,
};
use crate::render_backend::buffer::CommittedSurfaceBuffer;
use crate::wm::WorkspaceId;
use std::num::NonZeroU64;

const LEFT_BUTTON: u32 = 0x110;
const ESCAPE_KEY: u32 = 1;
const CARD_WIDTH: u32 = 132;
const CARD_HEIGHT: u32 = 76;

#[derive(Debug, PartialEq, Eq)]
enum OverviewMode {
    Workspaces,
    Application { app_id: Option<String>, root: u32 },
}

#[derive(Debug)]
pub(in crate::compositor) struct WorkspaceOverview {
    output: Option<OutputId>,
    workspace: WorkspaceId,
    mode: OverviewMode,
    cards: Vec<(WorkspaceId, RenderableSurface)>,
    pressed: Option<(OverviewTarget, (f64, f64))>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverviewTarget {
    Window(u32),
    Workspace(WorkspaceId),
    Background,
}

impl CompositorState {
    pub(in crate::compositor) fn workspace_overview_active(&self) -> bool {
        self.workspace_overview.is_some() && !self.session_lock.hides_content()
    }

    pub(in crate::compositor) fn workspace_overview_on_presenting_output(&self) -> bool {
        self.workspace_overview_active()
            && self.workspace_overview.as_ref().is_some_and(|overview| {
                overview.output == self.presenting_output.or(self.native_output_id)
            })
    }

    pub(in crate::compositor) fn toggle_workspace_overview(&mut self, application: bool) -> bool {
        if self.session_lock.hides_content()
            || self.wayland_pointer_dnd_routing_active()
            || self.implicit_pointer_grab.is_some()
            || self.topmost_popup_grab_surface_id().is_some()
            || self.active_locked_pointer_binding().is_some()
            || self.active_confined_pointer_binding().is_some()
            || self.window_interaction.is_some()
        {
            return false;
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
        if self
            .workspace_overview
            .as_ref()
            .is_some_and(|overview| overview.mode == mode)
        {
            return self.close_workspace_overview();
        }

        self.close_workspace_overview();
        self.restore_desktop_reveal("workspace-overview");
        if self.workspace_presentation.clear() {
            self.refresh_frame_work_visibility();
        }
        let output = self.workspace_manager.focused_output();
        let workspace = self.active_workspace();
        let cards = if mode == OverviewMode::Workspaces {
            let workspaces = self
                .workspace_manager
                .workspaces()
                .filter(|id| self.workspace_manager.workspace_output(*id) == output)
                .collect::<Vec<_>>();
            workspaces
                .into_iter()
                .filter_map(|id| {
                    self.create_workspace_overview_card(id, id == workspace)
                        .map(|card| (id, card))
                })
                .collect()
        } else {
            Vec::new()
        };
        self.workspace_overview = Some(WorkspaceOverview {
            output,
            workspace,
            mode,
            cards,
            pressed: None,
        });
        self.clear_pointer_focus();
        self.refresh_frame_work_visibility();
        self.rebuild_scene_work_index();
        self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        true
    }

    pub(in crate::compositor) fn close_workspace_overview(&mut self) -> bool {
        let Some(overview) = self.workspace_overview.take() else {
            return false;
        };
        for (_, surface) in overview.cards {
            self.remove_surface_scene_node(surface.surface_id);
            self.surface_presentation_generations
                .remove(&surface.surface_id);
        }
        self.refresh_frame_work_visibility();
        self.rebuild_scene_work_index();
        self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        self.refresh_pointer_focus_at_last_position();
        true
    }

    pub(in crate::compositor) fn workspace_overview_key(
        &mut self,
        key: u32,
        pressed: bool,
    ) -> bool {
        if !pressed && self.workspace_overview_keys.remove(&key) {
            return true;
        }
        if !self.workspace_overview_active() || (!pressed && self.pressed_keys.contains(&key)) {
            return false;
        }
        if pressed {
            if !self.pressed_keys.contains(&key) {
                self.workspace_overview_keys.insert(key);
            }
            if key == ESCAPE_KEY {
                self.close_workspace_overview();
            }
        }
        true
    }

    pub(in crate::compositor) fn workspace_overview_button(
        &mut self,
        button: u32,
        pressed: bool,
    ) -> bool {
        if !pressed && !self.workspace_overview_active() {
            return self.workspace_overview_buttons.remove(&button);
        }
        if !self.workspace_overview_active() {
            return false;
        }
        if pressed {
            self.workspace_overview_buttons.insert(button);
        } else if !self.workspace_overview_buttons.remove(&button) {
            return true;
        }
        if button != LEFT_BUTTON {
            return true;
        }

        let pointer = (self.last_pointer_x, self.last_pointer_y);
        let target = self.workspace_overview_target_at(pointer.0, pointer.1);
        let dragged = self.workspace_overview_drag().is_some();
        let Some(overview) = self.workspace_overview.as_mut() else {
            return true;
        };
        if pressed {
            overview.pressed = Some((target, pointer));
            return true;
        }
        match (overview.pressed.take(), target) {
            (Some((OverviewTarget::Window(root), _)), OverviewTarget::Workspace(workspace))
                if dragged =>
            {
                if let Some(window_id) = self.window_id_for_surface(root)
                    && self.move_window_family_to_workspace(window_id, workspace)
                {
                    self.refresh_workspace_overview_cards();
                }
            }
            (Some((start, _)), end) if start == end && !dragged => {
                self.close_workspace_overview();
                match end {
                    OverviewTarget::Window(root) => {
                        if self.workspace_manager.visible_special_workspace().is_some()
                            && let Some(workspace) =
                                self.regular_workspace_for_presentation_owner(root)
                        {
                            self.switch_workspace_leaving_special(workspace);
                        }
                        self.activate_root_window(root);
                    }
                    OverviewTarget::Workspace(workspace) => {
                        self.switch_workspace_leaving_special(workspace);
                    }
                    OverviewTarget::Background => {}
                }
            }
            _ => {}
        }
        if dragged {
            self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        }
        true
    }

    fn workspace_overview_drag(&self) -> Option<(u32, f64, f64)> {
        let (OverviewTarget::Window(root), (x, y)) = self.workspace_overview.as_ref()?.pressed?
        else {
            return None;
        };
        let dx = self.last_pointer_x - x;
        let dy = self.last_pointer_y - y;
        (dx.hypot(dy) >= 6.0).then_some((root, dx, dy))
    }

    pub(in crate::compositor) fn workspace_overview_dragged_root(&self) -> Option<u32> {
        self.workspace_overview_drag().map(|(root, _, _)| root)
    }

    pub(in crate::compositor) fn workspace_overview_pointer_moved(&mut self) {
        if self.workspace_overview.as_ref().is_some_and(|overview| {
            matches!(overview.pressed, Some((OverviewTarget::Window(_), _)))
        }) {
            self.advance_render_generation(RenderGenerationCause::WorkspaceOverview);
        }
    }

    fn workspace_overview_target_at(&self, x: f64, y: f64) -> OverviewTarget {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return OverviewTarget::Background;
        };
        let output = self.workspace_overview_area(overview);
        let cards = overview_card_rects(output, overview.cards.len());
        if let Some((index, _)) = cards
            .iter()
            .enumerate()
            .find(|(_, rect)| contains(**rect, x, y))
        {
            return OverviewTarget::Workspace(overview.cards[index].0);
        }
        let targets = self.native_frame_presentation_targets(&self.renderable_surfaces);
        self.workspace_overview_transforms(overview, &targets)
            .into_iter()
            .find(|transform| contains(transform.presented_rect, x, y))
            .map_or(OverviewTarget::Background, |transform| {
                OverviewTarget::Window(transform.root_surface_id)
            })
    }

    fn workspace_overview_area(&self, overview: &WorkspaceOverview) -> OutputRect {
        self.usable_output_geometry_for_location(WorkspaceLocation::Regular(overview.workspace))
    }

    fn workspace_overview_includes_window(&self, overview: &WorkspaceOverview, root: u32) -> bool {
        let Some(window) = self
            .window_id_for_surface(root)
            .and_then(|id| self.window(id))
        else {
            return false;
        };
        if !window.is_workspace_managed() || window.state.is_minimized() {
            return false;
        }
        let workspace = self.regular_workspace_for_presentation_owner(root);
        match &overview.mode {
            OverviewMode::Workspaces => workspace == Some(overview.workspace),
            OverviewMode::Application {
                app_id,
                root: focused,
            } => {
                let output = workspace.and_then(|id| self.workspace_manager.workspace_output(id));
                root == *focused
                    || (workspace.is_some()
                        && output == overview.output
                        && app_id
                            .as_ref()
                            .is_some_and(|id| window.metadata.app_id.as_ref() == Some(id)))
            }
        }
    }

    pub(in crate::compositor) fn workspace_overview_live_preview_workspace(
        &self,
        surface: u32,
    ) -> Option<WorkspaceId> {
        let overview = self.workspace_overview.as_ref()?;
        if self.session_lock.hides_content()
            || !matches!(overview.mode, OverviewMode::Application { .. })
        {
            return None;
        }
        let root = self.presentation_owner_root_for_surface(surface);
        self.workspace_overview_includes_window(overview, root)
            .then_some(overview.workspace)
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
            return self.workspace_overview_includes_window(overview, root)
                || self
                    .regular_workspace_for_presentation_owner(root)
                    .is_some_and(|workspace| {
                        self.workspace_manager.workspace_output(workspace) != overview.output
                            && self.surface_is_visible_in_active_scene(surface)
                    });
        }
        self.surface_is_visible_in_active_scene(surface)
    }

    pub(in crate::compositor) fn workspace_overview_card_surfaces(
        &self,
    ) -> impl Iterator<Item = RenderableSurface> + '_ {
        self.workspace_overview.iter().flat_map(|overview| {
            overview
                .cards
                .iter()
                .zip(overview_card_rects(
                    self.workspace_overview_area(overview),
                    overview.cards.len(),
                ))
                .filter_map(|((workspace, card), rect)| {
                    (self.workspace_manager.workspace_output(*workspace) == overview.output).then(
                        || {
                            let mut card = card.clone();
                            card.placement = SurfacePlacement::absolute_root_at(
                                rect.x().round() as i32,
                                rect.y().round() as i32,
                            );
                            card.render_target_size = BufferSize::new(
                                rect.width().round().max(1.0) as u32,
                                rect.height().round().max(1.0) as u32,
                            );
                            card
                        },
                    )
                })
        })
    }

    pub(in crate::compositor) fn project_workspace_overview(
        &self,
        presentation: &mut PresentationSceneSample,
        targets: &NativeFramePresentationTargets,
    ) {
        if !self.workspace_overview_on_presenting_output() {
            return;
        }
        let Some(overview) = self.workspace_overview.as_ref() else {
            return;
        };
        let mut transforms = self.workspace_overview_transforms(overview, targets);
        if let Some((root, dx, dy)) = self.workspace_overview_drag()
            && let Some(transform) = transforms
                .iter_mut()
                .find(|transform| transform.root_surface_id == root)
        {
            let rect = transform.presented_rect;
            if let Some(translated) =
                PresentationRect::new(rect.x() + dx, rect.y() + dy, rect.width(), rect.height())
            {
                transform.presented_rect = translated;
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
        presentation.transforms.extend(transforms);
    }

    pub(in crate::compositor) fn workspace_overview_dim(
        &self,
        surfaces: &[RenderableSurface],
        presentation: &PresentationSceneSample,
    ) -> SpecialWorkspaceDim {
        let Some(overview) = self.workspace_overview.as_ref() else {
            return SpecialWorkspaceDim::default();
        };
        let anchor = surfaces.iter().find(|surface| {
            let root = self.presentation_owner_root_for_surface(surface.surface_id);
            presentation.transform_for_root(root).is_some()
                || overview
                    .cards
                    .iter()
                    .any(|(_, card)| card.surface_id == root)
        });
        SpecialWorkspaceDim::new(0.38, anchor.map(|surface| surface.surface_id))
    }

    fn workspace_overview_transforms(
        &self,
        overview: &WorkspaceOverview,
        targets: &NativeFramePresentationTargets,
    ) -> Vec<PresentationGroupTransform> {
        let mut windows = targets
            .windows()
            .iter()
            .copied()
            .filter(|target| {
                self.workspace_overview_includes_window(overview, target.root_surface_id())
            })
            .collect::<Vec<_>>();
        windows.sort_by_key(|target| target.root_surface_id());
        let output = self.workspace_overview_area(overview);
        let cards = overview_card_rects(output, overview.cards.len());
        let top = cards
            .first()
            .map_or(output.y, |rect| rect.y() + rect.height());
        let margin = (output.width.min(output.height) * 0.035).clamp(3.0, 36.0);
        let Some(area) = PresentationRect::new(
            output.x + margin,
            top + margin,
            output.width - 2.0 * margin,
            output.y + output.height - top - 2.0 * margin,
        ) else {
            return Vec::new();
        };
        let geometry = windows
            .iter()
            .map(|window| window.canonical_rect())
            .collect::<Vec<_>>();
        windows
            .into_iter()
            .zip(window_grid(area, &geometry))
            .map(|(window, rect)| {
                PresentationGroupTransform::with_scene_node(
                    window.scene_node_id(),
                    window.root_surface_id(),
                    PresentationTransactionId::new(NonZeroU64::MAX),
                    PresentationRevisionId::new(NonZeroU64::MAX),
                    window.canonical_rect(),
                    rect,
                    false,
                )
            })
            .collect()
    }

    fn create_workspace_overview_card(
        &mut self,
        workspace: WorkspaceId,
        active: bool,
    ) -> Option<RenderableSurface> {
        let size = BufferSize::new(CARD_WIDTH, CARD_HEIGHT)?;
        let buffer = self.workspace_overview_card_buffer(size, workspace, active)?;
        let surface_id = self.allocate_surface_id();
        self.ensure_surface_scene_node(surface_id);
        Some(RenderableSurface {
            surface_id,
            x: 0,
            y: 0,
            width: size.width,
            height: size.height,
            placement: SurfacePlacement::absolute_root_at(0, 0),
            render_backend: Default::default(),
            render_placement: None,
            visual_clip: None,
            render_target_size: None,
            content_uv_extent: None,
            generation: self.render_generation,
            commit_sequence: crate::compositor::surface::SurfaceCommitSequence::initial(),
            buffer,
            buffer_scale: 1,
            buffer_transform: wl_output::Transform::Normal,
            viewport_source: None,
            viewport_destination: None,
            #[cfg(not(test))]
            opaque_region: Default::default(),
            damage: crate::compositor::surface::RenderableSurfaceDamage::full(),
        })
    }

    fn refresh_workspace_overview_cards(&mut self) {
        let Some(mut overview) = self.workspace_overview.take() else {
            return;
        };
        for (workspace, surface) in &mut overview.cards {
            if let Some(buffer) = self.workspace_overview_card_buffer(
                surface.buffer.size(),
                *workspace,
                *workspace == overview.workspace,
            ) {
                surface.buffer = buffer;
            }
        }
        self.workspace_overview = Some(overview);
    }

    fn workspace_overview_card_buffer(
        &mut self,
        size: BufferSize,
        workspace: WorkspaceId,
        active: bool,
    ) -> Option<CommittedSurfaceBuffer> {
        let identity = self.buffer_ids.allocate()?;
        let mut pixels = vec![0; (size.width * size.height) as usize];
        let output = self.output_geometry_for_location(WorkspaceLocation::Regular(workspace));
        let windows = self.window_stacking.iter().filter_map(|&id| {
            let window = self.window(id)?;
            if window.state.is_minimized()
                || self.regular_workspace_for_presentation_owner(window.root_surface_id)
                    != Some(workspace)
            {
                return None;
            }
            self.current_root_window_geometry(window.root_surface_id)
        });
        paint_workspace_card(
            &mut pixels,
            &self.decoration_theme,
            workspace,
            active,
            output,
            windows,
        );
        Some(CommittedSurfaceBuffer::shm_snapshot(identity, size, pixels))
    }
}

fn contains(rect: PresentationRect, x: f64, y: f64) -> bool {
    x >= rect.x() && x < rect.x() + rect.width() && y >= rect.y() && y < rect.y() + rect.height()
}

fn overview_card_rects(output: OutputRect, count: usize) -> Vec<PresentationRect> {
    if count == 0 {
        return Vec::new();
    }
    let gap = (output.width / (count as f64 * 10.0)).clamp(1.0, 12.0);
    let width = ((output.width - 2.0 * gap) / count as f64 - gap)
        .min(f64::from(CARD_WIDTH))
        .floor();
    let height = (width * f64::from(CARD_HEIGHT) / f64::from(CARD_WIDTH))
        .min(output.height * 0.2)
        .floor();
    let start = output.x + (output.width - (width + gap) * count as f64 + gap) / 2.0;
    (0..count)
        .filter_map(|index| {
            PresentationRect::new(
                (start + (width + gap) * index as f64).round(),
                (output.y + gap).round(),
                width,
                height,
            )
        })
        .collect()
}

fn window_grid(area: PresentationRect, windows: &[PresentationRect]) -> Vec<PresentationRect> {
    if windows.is_empty() {
        return Vec::new();
    }
    let count = windows.len();
    // Choose the grid that gives the thumbnails the most total area.
    let (columns, _) = (1..=count)
        .map(|columns| {
            let rows = count.div_ceil(columns);
            let width = area.width() / columns as f64;
            let height = area.height() / rows as f64;
            let score = windows
                .iter()
                .map(|rect| {
                    let scale = (width / rect.width()).min(height / rect.height()).min(1.0);
                    rect.width() * rect.height() * scale * scale
                })
                .sum::<f64>();
            (columns, score)
        })
        .max_by(|(_, left), (_, right)| left.total_cmp(right))
        .unwrap_or((1, 0.0));
    let width = area.width() / columns as f64;
    let height = area.height() / count.div_ceil(columns) as f64;
    windows
        .iter()
        .enumerate()
        .filter_map(|(index, rect)| {
            let row = index / columns;
            let row_count = (count - row * columns).min(columns);
            let x = area.x()
                + (area.width() - width * row_count as f64) / 2.0
                + width * (index % columns) as f64;
            let y = area.y() + height * row as f64;
            let scale = (0.89 * width / rect.width())
                .min(0.89 * height / rect.height())
                .min(1.0);
            let fitted_width = rect.width() * scale;
            let fitted_height = rect.height() * scale;
            PresentationRect::new(
                x + (width - fitted_width) / 2.0,
                y + (height - fitted_height) / 2.0,
                fitted_width,
                fitted_height,
            )
        })
        .collect()
}

fn paint_workspace_card(
    pixels: &mut [u32],
    theme: &DecorationThemeSnapshot,
    workspace: WorkspaceId,
    active: bool,
    output: OutputRect,
    windows: impl Iterator<Item = WindowGeometry>,
) {
    let width = CARD_WIDTH as usize;
    let height = CARD_HEIGHT as usize;
    for y in 0..height {
        for x in 0..width {
            let edge_x = x.min(width - x - 1);
            let edge_y = y.min(height - y - 1);
            let corner = (8usize.saturating_sub(edge_x), 8usize.saturating_sub(edge_y));
            if corner.0 * corner.0 + corner.1 * corner.1 > 64 {
                continue;
            }
            pixels[y * width + x] = if edge_x.min(edge_y) < 2 {
                if active { 0xff91_baff } else { 0xff58_6176 }
            } else if y < height - 24 {
                if active { 0xff34_5278 } else { 0xff2b_3447 }
            } else {
                0xff1a_2230
            };
        }
    }
    let (left, top, preview_width, preview_height) = (11, 8, width - 22, height - 40);
    let scale = (preview_width as f64 / output.width).min(preview_height as f64 / output.height);
    let x_offset = left as f64 + (preview_width as f64 - output.width * scale) / 2.0;
    let y_offset = top as f64 + (preview_height as f64 - output.height * scale) / 2.0;
    for window in windows {
        let x = |x: f64| {
            (x_offset + (x - output.x) * scale)
                .clamp(left as f64, (left + preview_width) as f64)
                .round() as usize
        };
        let y = |y: f64| {
            (y_offset + (y - output.y) * scale)
                .clamp(top as f64, (top + preview_height) as f64)
                .round() as usize
        };
        let x1 = x(f64::from(window.placement.local_x));
        let x2 = x(f64::from(window.placement.local_x) + f64::from(window.width));
        let y1 = y(f64::from(window.placement.local_y));
        let y2 = y(f64::from(window.placement.local_y) + f64::from(window.height));
        for row in y1..y2 {
            let color = if row == y1 { 0xffb8_c9e2 } else { 0xff74_89a7 };
            pixels[row * width + x1..row * width + x2].fill(color);
        }
    }

    if let Some(title) = theme.rasterize_title(
        &workspace.to_string(),
        DecorationRect::new(0, 0, CARD_WIDTH - 16, 22),
        [255; 4],
        1.0,
    ) {
        let label_width = title.asset.width() as usize;
        let left = (width - label_width) / 2;
        for (index, rgba) in title.asset.rgba_premultiplied().chunks_exact(4).enumerate() {
            let alpha = u32::from(rgba[3]);
            let blend = |background: u32| alpha + (background * (255 - alpha) + 127) / 255;
            let pixel = (height - 23 + index / label_width) * width + left + index % label_width;
            pixels[pixel] = 0xff00_0000 | blend(0x1a) << 16 | blend(0x22) << 8 | blend(0x30);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::WindowManagementState;

    fn workspace(value: u32) -> WorkspaceId {
        WorkspaceId::new(value).unwrap()
    }

    fn overview_fixture() -> CompositorState {
        let mut state = CompositorState::default();
        state.set_output_size(1440, 900);
        let roots = [301, 302];
        let windows = roots.map(|root| (root, WindowId::from_raw(u64::from(root)).unwrap()));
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

    #[test]
    fn workspace_overview_drag_moves_window_family_and_keeps_overview_open() {
        let mut state = overview_fixture();
        let original = state.current_root_window_geometry(301).unwrap();
        assert!(state.toggle_workspace_overview(false));
        let scene = state
            .workspace_frame_presentation_scene_at(AnimationTime::from_nanos(0))
            .unwrap();
        let targets = state.native_frame_presentation_targets(&scene.surfaces);
        let transforms = state
            .workspace_overview_transforms(state.workspace_overview.as_ref().unwrap(), &targets);
        let window = transforms
            .iter()
            .find(|transform| transform.root_surface_id == 301)
            .unwrap()
            .presented_rect;
        let center = |rect: PresentationRect| {
            (
                rect.x() + rect.width() / 2.0,
                rect.y() + rect.height() / 2.0,
            )
        };
        let (x, y) = center(window);
        state.send_pointer_motion(x, y);
        state.send_pointer_button(LEFT_BUTTON, true);

        let overview = state.workspace_overview.as_ref().unwrap();
        let cards = overview_card_rects(
            state.workspace_overview_area(overview),
            overview.cards.len(),
        );
        let (x, y) = center(cards[1]);
        state.send_pointer_motion(x, y);
        assert_eq!(state.workspace_overview_dragged_root(), Some(301));
        state.send_pointer_button(LEFT_BUTTON, false);

        assert!(state.workspace_overview_active());
        assert_eq!(state.active_workspace(), workspace(1));
        assert_eq!(
            state.regular_workspace_for_presentation_owner(301),
            Some(workspace(2))
        );
        assert_eq!(state.current_root_window_geometry(301), Some(original));
    }

    #[test]
    fn workspace_overview_card_click_switches_workspace() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        let overview = state.workspace_overview.as_ref().unwrap();
        let cards = overview_card_rects(
            state.workspace_overview_area(overview),
            overview.cards.len(),
        );
        state.send_pointer_motion(cards[1].x() + 5.0, cards[1].y() + 5.0);
        state.send_pointer_button(LEFT_BUTTON, true);
        state.send_pointer_button(LEFT_BUTTON, false);
        assert_eq!(state.active_workspace(), workspace(2));
        assert!(!state.workspace_overview_active());
    }

    #[test]
    fn workspace_overview_escape_discards_the_drag_and_consumes_releases() {
        let mut state = overview_fixture();
        assert!(state.toggle_workspace_overview(false));
        let scene = state
            .workspace_frame_presentation_scene_at(AnimationTime::from_nanos(0))
            .unwrap();
        let targets = state.native_frame_presentation_targets(&scene.surfaces);
        let transforms = state
            .workspace_overview_transforms(state.workspace_overview.as_ref().unwrap(), &targets);
        let window = transforms
            .iter()
            .find(|transform| transform.root_surface_id == 301)
            .unwrap()
            .presented_rect;
        state.send_pointer_motion(window.x() + 10.0, window.y() + 10.0);
        state.send_pointer_button(LEFT_BUTTON, true);
        assert!(state.workspace_overview_key(ESCAPE_KEY, true));
        assert!(!state.workspace_overview_active());
        assert!(state.workspace_overview_key(ESCAPE_KEY, false));
        assert!(state.workspace_overview_button(LEFT_BUTTON, false));
        assert_eq!(
            state.regular_workspace_for_presentation_owner(301),
            Some(workspace(1))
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
    fn workspace_overview_grid_preserves_aspect_ratio_and_separates_windows() {
        let area = PresentationRect::new(-1200.0, 180.0, 1100.0, 600.0).unwrap();
        let wide = PresentationRect::new(0.0, 0.0, 1000.0, 500.0).unwrap();
        let tall = PresentationRect::new(0.0, 0.0, 400.0, 800.0).unwrap();
        let cells = window_grid(area, &[wide, tall]);
        assert_eq!(cells.len(), 2);
        assert!((cells[0].width() / cells[0].height() - 2.0).abs() < 0.01);
        assert!((cells[1].width() / cells[1].height() - 0.5).abs() < 0.01);
        assert!(cells[0].x() >= area.x());
        assert!(cells[0].x() + cells[0].width() <= cells[1].x());
        assert!(cells[1].x() + cells[1].width() <= area.x() + area.width());
    }
}
