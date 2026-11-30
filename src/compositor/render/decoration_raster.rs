use super::*;

pub(super) fn draw_decoration_instance(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    instance: &DecorationRenderInstance,
    output_scale: f64,
    presentation_opacity: f32,
    clip: Option<OutputRect>,
) {
    let output_clip = clip.map(|clip| ServerFrameRect {
        color: ServerFrameColor::Border,
        x: clip.x,
        y: clip.y,
        width: clip.width,
        height: clip.height,
    });
    for primitive in &instance.plan.primitives {
        match primitive {
            DecorationRenderPrimitive::SolidRect { rect, color } => {
                let output_rect = decoration_output_rect(instance, *rect, output_scale);
                if let Some(clip) = clip {
                    fill_decoration_rect_clipped(
                        frame,
                        frame_width,
                        frame_height,
                        output_rect,
                        *color,
                        presentation_opacity,
                        clip,
                    );
                } else {
                    fill_decoration_rect(
                        frame,
                        frame_width,
                        frame_height,
                        output_rect,
                        *color,
                        presentation_opacity,
                    );
                }
            }
            DecorationRenderPrimitive::Image { rect, asset } => {
                draw_decoration_raster_asset(
                    frame,
                    frame_width,
                    frame_height,
                    decoration_output_rect(instance, *rect, output_scale),
                    asset,
                    output_clip,
                    presentation_opacity,
                );
            }
            DecorationRenderPrimitive::Text {
                rect, clip, asset, ..
            } => {
                let primitive_clip = decoration_output_rect(instance, *clip, output_scale);
                let Some(effective_clip) = (match output_clip {
                    Some(scene_clip) => intersect_server_frame_rect(primitive_clip, scene_clip),
                    None => Some(primitive_clip),
                }) else {
                    continue;
                };
                draw_decoration_text(
                    frame,
                    frame_width,
                    frame_height,
                    decoration_output_rect(instance, *rect, output_scale),
                    effective_clip,
                    asset,
                    output_scale,
                    presentation_opacity,
                );
            }
        }
    }
}

fn fill_decoration_rect_clipped(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    color: [u8; 4],
    presentation_opacity: f32,
    clip: OutputRect,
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
    fill_decoration_rect(
        frame,
        frame_width,
        frame_height,
        ServerFrameRect {
            color: ServerFrameColor::Border,
            x: clipped.x,
            y: clipped.y,
            width: clipped.width,
            height: clipped.height,
        },
        color,
        presentation_opacity,
    );
}

fn intersect_server_frame_rect(
    left: ServerFrameRect,
    right: ServerFrameRect,
) -> Option<ServerFrameRect> {
    let intersection = (OutputRect {
        x: left.x,
        y: left.y,
        width: left.width,
        height: left.height,
    })
    .intersection(OutputRect {
        x: right.x,
        y: right.y,
        width: right.width,
        height: right.height,
    })?;
    Some(ServerFrameRect {
        color: left.color,
        x: intersection.x,
        y: intersection.y,
        width: intersection.width,
        height: intersection.height,
    })
}

fn decoration_output_rect(
    instance: &DecorationRenderInstance,
    rect: DecorationRect,
    output_scale: f64,
) -> ServerFrameRect {
    ServerFrameRect {
        color: ServerFrameColor::Border,
        x: scale_logical_coordinate(instance.origin_x.saturating_add(rect.x), output_scale),
        y: scale_logical_coordinate(instance.origin_y.saturating_add(rect.y), output_scale),
        width: scale_logical_extent(rect.width, output_scale),
        height: scale_logical_extent(rect.height, output_scale),
    }
}

fn fill_decoration_rect(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    color: [u8; 4],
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
    let pixel = rgba_to_pixel(scale_premultiplied_rgba(color, presentation_opacity));
    let frame_width = frame_width as usize;
    for target_y in start_y..end_y {
        let row_start = target_y as usize * frame_width + start_x as usize;
        let row_end = row_start + (end_x - start_x) as usize;
        if let Some(row) = frame.get_mut(row_start..row_end) {
            row.fill(pixel);
        }
    }
}

fn draw_decoration_raster_asset(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    asset: &crate::compositor::decoration::raster::DecorationRasterAsset,
    clip: Option<ServerFrameRect>,
    presentation_opacity: f32,
) {
    let clip_left = clip.map_or(rect.x, |clip| clip.x).max(rect.x).max(0);
    let clip_top = clip.map_or(rect.y, |clip| clip.y).max(rect.y).max(0);
    let clip_right = clip.map_or_else(
        || rect.x.saturating_add(rect.width as i32),
        |clip| clip.x.saturating_add(clip.width as i32),
    );
    let clip_bottom = clip.map_or_else(
        || rect.y.saturating_add(rect.height as i32),
        |clip| clip.y.saturating_add(clip.height as i32),
    );
    let start_x = i64::from(clip_left);
    let start_y = i64::from(clip_top);
    let end_x = i64::from(rect.x)
        .saturating_add(i64::from(rect.width))
        .min(i64::from(frame_width))
        .min(i64::from(clip_right));
    let end_y = i64::from(rect.y)
        .saturating_add(i64::from(rect.height))
        .min(i64::from(frame_height))
        .min(i64::from(clip_bottom));
    if start_x >= end_x || start_y >= end_y || rect.width == 0 || rect.height == 0 {
        return;
    }
    let pixels = asset.rgba_premultiplied();
    let asset_width = asset.width() as usize;
    for target_y in start_y..end_y {
        let local_y = target_y.saturating_sub(i64::from(rect.y)) as u32;
        let source_y = (u64::from(local_y) * u64::from(asset.height()) / u64::from(rect.height))
            .min(u64::from(asset.height().saturating_sub(1))) as usize;
        for target_x in start_x..end_x {
            let local_x = target_x.saturating_sub(i64::from(rect.x)) as u32;
            let source_x = (u64::from(local_x) * u64::from(asset.width()) / u64::from(rect.width))
                .min(u64::from(asset.width().saturating_sub(1)))
                as usize;
            let source_index = (source_y * asset_width + source_x) * 4;
            let Some(source) = pixels.get(source_index..source_index + 4) else {
                continue;
            };
            if source[3] == 0 {
                continue;
            }
            let index = target_y as usize * frame_width as usize + target_x as usize;
            let Some(destination) = frame.get_mut(index) else {
                continue;
            };
            let scaled = scale_premultiplied_rgba(
                [source[0], source[1], source[2], source[3]],
                presentation_opacity,
            );
            *destination = blend_premultiplied_rgba(*destination, &scaled);
        }
    }
}

pub(super) fn blend_premultiplied_rgba(destination: u32, source: &[u8]) -> u32 {
    let source_alpha = u32::from(source[3]);
    let inverse_alpha = 255 - source_alpha;
    let destination_alpha = destination >> 24;
    let output_alpha =
        source_alpha.saturating_add(destination_alpha.saturating_mul(inverse_alpha) / 255);
    let destination_red = (destination >> 16) & 0xff;
    let destination_green = (destination >> 8) & 0xff;
    let destination_blue = destination & 0xff;
    let red = u32::from(source[0])
        .saturating_add(destination_red.saturating_mul(inverse_alpha) / 255)
        .min(255);
    let green = u32::from(source[1])
        .saturating_add(destination_green.saturating_mul(inverse_alpha) / 255)
        .min(255);
    let blue = u32::from(source[2])
        .saturating_add(destination_blue.saturating_mul(inverse_alpha) / 255)
        .min(255);
    (output_alpha << 24) | (red << 16) | (green << 8) | blue
}

#[allow(clippy::too_many_arguments)]
fn draw_decoration_text(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    rect: ServerFrameRect,
    clip: ServerFrameRect,
    asset: &crate::compositor::decoration::raster::DecorationRasterAsset,
    _output_scale: f64,
    presentation_opacity: f32,
) {
    draw_decoration_raster_asset(
        frame,
        frame_width,
        frame_height,
        rect,
        asset,
        Some(clip),
        presentation_opacity,
    );
}

pub(super) fn scale_premultiplied_rgba(color: [u8; 4], opacity: f32) -> [u8; 4] {
    let opacity = opacity.clamp(0.0, 1.0);
    color.map(|channel| (f32::from(channel) * opacity).round() as u8)
}

pub(super) fn rgba_to_pixel(color: [u8; 4]) -> u32 {
    (u32::from(color[3]) << 24)
        | (u32::from(color[0]) << 16)
        | (u32::from(color[1]) << 8)
        | u32::from(color[2])
}
