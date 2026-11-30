use super::*;

pub fn cursor_damage_rect(
    cursor_x: i32,
    cursor_y: i32,
    frame_width: u32,
    frame_height: u32,
    cursor_image: &CompositorCursorImage,
) -> Option<SurfaceDamageRect> {
    let (top_left_x, top_left_y) = cursor_image.top_left(cursor_x, cursor_y);
    let left = i64::from(top_left_x).clamp(0, i64::from(frame_width));
    let top = i64::from(top_left_y).clamp(0, i64::from(frame_height));
    let right = i64::from(top_left_x)
        .checked_add(i64::from(cursor_image.width))?
        .clamp(0, i64::from(frame_width));
    let bottom = i64::from(top_left_y)
        .checked_add(i64::from(cursor_image.height))?
        .clamp(0, i64::from(frame_height));
    (right > left && bottom > top).then_some(SurfaceDamageRect {
        x: u32::try_from(left).ok()?,
        y: u32::try_from(top).ok()?,
        width: u32::try_from(right - left).ok()?,
        height: u32::try_from(bottom - top).ok()?,
    })
}

pub fn normalized_output_scale(output_scale: f64) -> f64 {
    if output_scale.is_finite() && output_scale > 0.0 {
        output_scale
    } else {
        1.0
    }
}

pub fn output_scale_key(output_scale: f64) -> u32 {
    (normalized_output_scale(output_scale) * f64::from(OUTPUT_SCALE_DENOMINATOR))
        .round()
        .max(1.0) as u32
}

pub fn scale_logical_coordinate(value: i32, output_scale: f64) -> i32 {
    (f64::from(value) * normalized_output_scale(output_scale)).round() as i32
}

pub fn scale_logical_extent(value: u32, output_scale: f64) -> u32 {
    if value == 0 {
        0
    } else {
        (f64::from(value) * normalized_output_scale(output_scale))
            .round()
            .max(1.0) as u32
    }
}

pub(super) fn i32_saturating_add_u32(value: i32, addend: u32) -> i32 {
    i64::from(value)
        .saturating_add(i64::from(addend))
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

pub fn scale_desktop_visual_state(
    visual_state: DesktopVisualState,
    output_scale: f64,
) -> DesktopVisualState {
    let Some((cursor_x, cursor_y)) = visual_state.cursor else {
        return visual_state;
    };
    DesktopVisualState::with_cursor(
        scale_logical_coordinate(cursor_x, output_scale),
        scale_logical_coordinate(cursor_y, output_scale),
    )
}
