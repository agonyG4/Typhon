use super::*;

pub fn compose_output(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surfaces: &[RenderableSurface],
    visual_state: DesktopVisualState,
) {
    frame.fill(OUTPUT_BACKGROUND);
    draw_client_surfaces(frame, frame_width, frame_height, surfaces);

    if let Some((cursor_x, cursor_y)) = visual_state.cursor {
        let cursor_image = shared_compositor_cursor_image();
        draw_cursor(
            frame,
            frame_width,
            frame_height,
            cursor_x,
            cursor_y,
            &cursor_image,
        );
    }
}

pub(super) fn draw_client_surfaces(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surfaces: &[RenderableSurface],
) {
    draw_client_surfaces_scaled(frame, frame_width, frame_height, surfaces, 1.0);
}

pub(super) fn draw_client_surfaces_scaled(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surfaces: &[RenderableSurface],
    output_scale: f64,
) {
    let snapshots = scene_surface_snapshots(surfaces, output_scale);
    draw_client_surfaces_scaled_with_snapshots(
        frame,
        frame_width,
        frame_height,
        surfaces,
        &snapshots,
        output_scale,
        None,
    );
}

fn draw_client_surfaces_scaled_with_snapshots(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surfaces: &[RenderableSurface],
    snapshots: &[SceneSurfaceSnapshot],
    _output_scale: f64,
    clip: Option<OutputRect>,
) {
    for (surface, snapshot) in surfaces.iter().zip(snapshots) {
        draw_client_surface_with_snapshot(
            frame,
            frame_width,
            frame_height,
            surface,
            snapshot,
            1.0,
            clip,
        );
    }
}

pub(super) struct WindowVisualDrawRequest<'a> {
    pub(super) frame: &'a mut [u32],
    pub(super) frame_width: u32,
    pub(super) frame_height: u32,
    pub(super) surfaces: &'a [RenderableSurface],
    pub(super) snapshots: &'a [SceneSurfaceSnapshot],
    pub(super) output_scale: f64,
    pub(super) decorations: &'a [DecorationRenderInstance],
    pub(super) popup_surface_ids: &'a [u32],
    pub(super) presentation_opacities: &'a HashMap<u32, f32>,
    pub(super) presentation_clips: &'a HashMap<u32, PresentationClipRect>,
    pub(super) presentation_owner_roots: &'a HashMap<u32, u32>,
    pub(super) special_workspace_dim: SpecialWorkspaceDim,
    pub(super) clip: Option<OutputRect>,
}

pub(super) fn draw_window_visual_groups(request: WindowVisualDrawRequest<'_>) {
    let WindowVisualDrawRequest {
        frame,
        frame_width,
        frame_height,
        surfaces,
        snapshots,
        output_scale,
        decorations,
        popup_surface_ids,
        presentation_opacities,
        presentation_clips,
        presentation_owner_roots,
        special_workspace_dim,
        clip,
    } = request;
    let groups = window_visual_stack_order_with_popups(surfaces, decorations, popup_surface_ids);
    let group_count = groups.len();
    let dim_group_index = special_workspace_dim.group_index(&groups, surfaces);
    for (group_index, group) in groups.into_iter().enumerate() {
        if dim_group_index == Some(group_index) {
            darken_output_rect_for_special_workspace_dim(
                frame,
                frame_width,
                frame_height,
                special_workspace_dim,
                clip,
            );
        }
        let owner_root = presentation_owner_roots
            .get(&group.root_surface_id())
            .copied()
            .unwrap_or_else(|| {
                group
                    .decoration_index()
                    .and_then(|index| decorations.get(index))
                    .map(DecorationRenderInstance::root_surface_id)
                    .unwrap_or_else(|| group.root_surface_id())
            });
        let group_clip = presentation_clips.get(&owner_root).copied();
        if group_clip.is_some_and(PresentationClipRect::is_empty) {
            continue;
        }
        let effective_clip = group_clip
            .map(|clip| presentation_clip_output_rect(clip, output_scale))
            .map_or(clip, |group_clip| {
                clip.map_or(Some(group_clip), |damage| damage.intersection(group_clip))
            });
        if group_clip.is_some() && effective_clip.is_none() {
            continue;
        }
        for &surface_index in group.surface_indices() {
            let Some((surface, snapshot)) = surfaces
                .get(surface_index)
                .zip(snapshots.get(surface_index))
            else {
                continue;
            };
            draw_client_surface_with_snapshot(
                frame,
                frame_width,
                frame_height,
                surface,
                snapshot,
                presentation_opacities
                    .get(
                        &presentation_owner_roots
                            .get(&surface.surface_id)
                            .copied()
                            .unwrap_or(surface.surface_id),
                    )
                    .copied()
                    .unwrap_or(1.0),
                effective_clip,
            );
        }
        if let Some(decoration_index) = group.decoration_index()
            && let Some(decoration) = decorations.get(decoration_index)
        {
            draw_decoration_instance(
                frame,
                frame_width,
                frame_height,
                decoration,
                output_scale,
                presentation_opacities
                    .get(&owner_root)
                    .copied()
                    .unwrap_or(1.0),
                effective_clip,
            );
        }
    }
    if dim_group_index == Some(group_count) {
        darken_output_rect_for_special_workspace_dim(
            frame,
            frame_width,
            frame_height,
            special_workspace_dim,
            clip,
        );
    }
}

/// Premultiplied black over-composite: each color channel keeps `1 - alpha`
/// of its value. The alpha byte of the frame pixel is left untouched.
fn darken_output_rect_for_special_workspace_dim(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    dim: SpecialWorkspaceDim,
    clip: Option<OutputRect>,
) {
    if !dim.is_active() {
        return;
    }
    let Some(rect) = clip
        .unwrap_or_else(|| OutputRect::full(frame_width, frame_height))
        .clipped_to_output(frame_width, frame_height)
    else {
        return;
    };
    let keep = 255 - u32::from(dim.premultiplied_rgba()[3]);
    let scale = |channel: u32| (channel * keep + 127) / 255;
    let frame_width = frame_width as usize;
    let left = rect.x as usize;
    let row_width = rect.width as usize;
    for output_y in rect.y as usize..(rect.y as usize).saturating_add(rect.height as usize) {
        let row_start = output_y.saturating_mul(frame_width).saturating_add(left);
        let Some(row) = frame.get_mut(row_start..row_start.saturating_add(row_width)) else {
            continue;
        };
        for pixel in row {
            let color = *pixel;
            let red = scale((color >> 16) & 0xff);
            let green = scale((color >> 8) & 0xff);
            let blue = scale(color & 0xff);
            *pixel = (color & 0xff00_0000) | (red << 16) | (green << 8) | blue;
        }
    }
}

fn draw_client_surface_with_snapshot(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surface: &RenderableSurface,
    snapshot: &SceneSurfaceSnapshot,
    presentation_opacity: f32,
    clip: Option<OutputRect>,
) {
    if let Some(backing) = snapshot.backing_target {
        let rect = ServerFrameRect {
            color: ServerFrameColor::XwaylandBacking,
            x: backing.x(),
            y: backing.y(),
            width: backing.width(),
            height: backing.height(),
        };
        match clip {
            Some(clip) => fill_rect_clipped_with_opacity(
                frame,
                frame_width,
                frame_height,
                rect,
                clip,
                presentation_opacity,
            ),
            None => {
                fill_rect_with_opacity(frame, frame_width, frame_height, rect, presentation_opacity)
            }
        }
    }

    for plan in &snapshot.content_regions {
        if clip.is_some_and(|clip| !plan.content_target.output_rect().intersects(clip)) {
            continue;
        }
        blit_surface_with_plan(
            frame,
            frame_width,
            frame_height,
            surface,
            *plan,
            presentation_opacity,
            clip,
        );
    }
}
