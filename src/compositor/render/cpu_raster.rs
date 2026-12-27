use super::*;

pub(super) fn draw_client_cursor(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    cursor: ClientCursorRenderState<'_>,
    output_scale: f64,
) {
    let target = SurfaceTargetRect {
        x: scale_logical_coordinate(
            cursor.logical_x.saturating_add(cursor.surface.x),
            output_scale,
        ),
        y: scale_logical_coordinate(
            cursor.logical_y.saturating_add(cursor.surface.y),
            output_scale,
        ),
        width: scale_logical_extent(cursor.surface.width, output_scale),
        height: scale_logical_extent(cursor.surface.height, output_scale),
    };
    blit_surface_to_rect_clipped(
        frame,
        frame_width,
        frame_height,
        cursor.surface,
        target,
        None,
    );
}

pub(super) fn draw_cursor(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    cursor_x: i32,
    cursor_y: i32,
    cursor_image: &CompositorCursorImage,
) {
    let (top_left_x, top_left_y) = cursor_image.top_left(cursor_x, cursor_y);
    for row in 0..cursor_image.height {
        for column in 0..cursor_image.width {
            let source_index = row
                .saturating_mul(cursor_image.width)
                .saturating_add(column) as usize;
            let Some(&source) = cursor_image.pixels_argb8888.get(source_index) else {
                continue;
            };
            if source >> 24 == 0 {
                continue;
            }
            let target_x = top_left_x.saturating_add(column as i32);
            let target_y = top_left_y.saturating_add(row as i32);
            if !(0..frame_width as i32).contains(&target_x)
                || !(0..frame_height as i32).contains(&target_y)
            {
                continue;
            }

            let pixel_index = (target_y as u32 * frame_width + target_x as u32) as usize;
            if let Some(pixel) = frame.get_mut(pixel_index) {
                *pixel = blend_premultiplied_argb_over_opaque(source, *pixel);
            }
        }
    }
}

pub(super) fn blit_surface_to_rect_clipped(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surface: &RenderableSurface,
    target: SurfaceTargetRect,
    clip: Option<OutputRect>,
) {
    let plan = surface_render_plan(surface, target);
    blit_surface_with_plan(frame, frame_width, frame_height, surface, plan, 1.0, clip);
}

pub(super) fn blit_surface_with_plan(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    surface: &RenderableSurface,
    plan: SurfaceRenderPlan,
    presentation_opacity: f32,
    clip: Option<OutputRect>,
) {
    let presentation_opacity = presentation_opacity * surface.alpha_factor();
    if presentation_opacity <= 0.0 {
        return;
    }
    let Some(surface_pixels) = surface.cpu_pixels() else {
        return;
    };
    let target = plan.content_target;
    let output_clip = match clip {
        Some(clip) => {
            let Some(clip) = clip.clipped_to_output(frame_width, frame_height) else {
                return;
            };
            clip
        }
        None => OutputRect::full(frame_width, frame_height),
    };
    let Some(target_clip) = target
        .output_rect()
        .intersection(output_clip)
        .and_then(|rect| rect.clipped_to_output(frame_width, frame_height))
    else {
        return;
    };

    let start_x = target_clip.left();
    let start_y = target_clip.top();
    let end_x = target_clip.right();
    let end_y = target_clip.bottom();

    let buffer_size = surface.buffer_size();
    let buffer_width = buffer_size.width as usize;
    let buffer_height = buffer_size.height as usize;
    let frame_width = frame_width as usize;
    if buffer_width == 0 || buffer_height == 0 || target.width == 0 || target.height == 0 {
        return;
    }

    if !plan.edge_fill
        && plan.mapping.is_some_and(SurfaceBufferMapping::is_identity)
        && buffer_size.width == target.width
        && buffer_size.height == target.height
    {
        let row_width = (end_x - start_x) as usize;
        let source_x = (start_x - i64::from(target.x)) as usize;
        for row_y in start_y..end_y {
            let source_y = (row_y - i64::from(target.y)) as usize;
            let source_start = source_y * buffer_width + source_x;
            let target_start = row_y as usize * frame_width + start_x as usize;
            let Some(source_row) = surface_pixels.get(source_start..source_start + row_width)
            else {
                continue;
            };
            let Some(target_row) = frame.get_mut(target_start..target_start + row_width) else {
                continue;
            };
            if presentation_opacity >= 1.0 && source_row_is_opaque(source_row) {
                target_row.copy_from_slice(source_row);
            } else {
                for (source, target) in source_row.iter().copied().zip(target_row.iter_mut()) {
                    *target = blend_premultiplied_argb_over_opaque(
                        scale_premultiplied_argb(source, presentation_opacity),
                        *target,
                    );
                }
            }
        }
        return;
    }

    let target_width = target.width as f32;
    let target_height = target.height as f32;
    for row_y in start_y..end_y {
        let local_y = row_y - i64::from(target.y);
        let target_start = row_y as usize * frame_width + start_x as usize;
        let Some(target_row) =
            frame.get_mut(target_start..target_start + (end_x - start_x) as usize)
        else {
            continue;
        };
        for (column, target_pixel) in target_row.iter_mut().enumerate() {
            let local_x = (start_x - i64::from(target.x)) + column as i64;
            let uv = plan.content_uv.sample(
                (local_x as f32 + 0.5) / target_width,
                (local_y as f32 + 0.5) / target_height,
            );
            let source_x = (uv[0] * buffer_size.width as f32)
                .floor()
                .clamp(0.0, buffer_size.width.saturating_sub(1) as f32)
                as usize;
            let source_y = (uv[1] * buffer_size.height as f32)
                .floor()
                .clamp(0.0, buffer_size.height.saturating_sub(1) as f32)
                as usize;
            let source_index = source_y * buffer_width + source_x;
            if let Some(source) = surface_pixels.get(source_index).copied() {
                *target_pixel = blend_premultiplied_argb_over_opaque(
                    scale_premultiplied_argb(source, presentation_opacity),
                    *target_pixel,
                );
            }
        }
    }
}

pub(super) fn fill_output_background_rect(
    scene: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: OutputRect,
) {
    let Some(rect) = rect.clipped_to_output(frame_width, frame_height) else {
        return;
    };

    let frame_width = frame_width as usize;
    let left = rect.x as usize;
    let top = rect.y as usize;
    let row_width = rect.width as usize;
    for output_y in top..top.saturating_add(rect.height as usize) {
        let row_start = output_y.saturating_mul(frame_width).saturating_add(left);
        let row_end = row_start.saturating_add(row_width);
        let Some(scene_row) = scene.get_mut(row_start..row_end) else {
            continue;
        };
        scene_row.fill(OUTPUT_BACKGROUND);
    }
}

pub(super) fn source_row_is_opaque(row: &[u32]) -> bool {
    row.iter().all(|pixel| pixel >> 24 == 0xff)
}

pub(super) fn scale_premultiplied_argb(pixel: u32, opacity: f32) -> u32 {
    if opacity >= 1.0 {
        return pixel;
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let scale = |channel: u32| (channel as f32 * opacity).round() as u32;
    (scale(pixel >> 24) << 24)
        | (scale((pixel >> 16) & 0xff) << 16)
        | (scale((pixel >> 8) & 0xff) << 8)
        | scale(pixel & 0xff)
}

pub(super) fn fill_rect_clipped_with_opacity(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    clip: OutputRect,
    presentation_opacity: f32,
) {
    let Some(clipped) = (OutputRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    })
    .intersection(clip)
    .and_then(|rect| rect.clipped_to_output(frame_width, frame_height)) else {
        return;
    };

    fill_rect_with_opacity(
        frame,
        frame_width,
        frame_height,
        ServerFrameRect {
            color: rect.color,
            x: clipped.x,
            y: clipped.y,
            width: clipped.width,
            height: clipped.height,
        },
        presentation_opacity,
    );
}

pub(super) fn fill_rect_with_opacity(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    presentation_opacity: f32,
) {
    let start_x = i64::from(rect.x).max(0);
    let start_y = i64::from(rect.y).max(0);
    let end_x = i64::from(rect.x)
        .saturating_add(i64::from(rect.width))
        .min(i64::from(frame_width));
    let end_y = i64::from(rect.y)
        .saturating_add(i64::from(rect.height))
        .min(i64::from(frame_height));

    if start_x >= end_x || start_y >= end_y {
        return;
    }

    let frame_width = frame_width as usize;
    let color = scale_premultiplied_argb(rect.color.pixel(), presentation_opacity);
    for target_y in start_y..end_y {
        let row_start = target_y as usize * frame_width + start_x as usize;
        let row_end = row_start + (end_x - start_x) as usize;
        if let Some(row) = frame.get_mut(row_start..row_end) {
            row.fill(color);
        }
    }
}

pub(super) fn blend_premultiplied_argb_over_opaque(source: u32, target: u32) -> u32 {
    let alpha = (source >> 24) & 0xff;
    if alpha == 0 {
        return target;
    }
    if alpha == 0xff {
        return source;
    }

    let inverse_alpha = 255 - alpha;
    let source_red = (source >> 16) & 0xff;
    let source_green = (source >> 8) & 0xff;
    let source_blue = source & 0xff;
    let target_red = (target >> 16) & 0xff;
    let target_green = (target >> 8) & 0xff;
    let target_blue = target & 0xff;

    let red = blend_premultiplied_channel(source_red, target_red, inverse_alpha);
    let green = blend_premultiplied_channel(source_green, target_green, inverse_alpha);
    let blue = blend_premultiplied_channel(source_blue, target_blue, inverse_alpha);

    0xff00_0000 | (red << 16) | (green << 8) | blue
}

fn blend_premultiplied_channel(source: u32, target: u32, inverse_alpha: u32) -> u32 {
    source
        .saturating_add((target * inverse_alpha + 127) / 255)
        .min(255)
}
