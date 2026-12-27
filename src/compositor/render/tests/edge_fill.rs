//! What a frame larger than a stalled client's content is filled with.

use super::*;

const SIZE: (u32, u32) = (24, 20);
const HEADER: u32 = 0xff10_2030;
const BODY: u32 = 0xff40_5060;
const FOOTER: u32 = 0xff70_8090;

/// An opaque 12x10 content at 6,5 with rows of different colors. With
/// `rounded`, its corner pixels are transparent.
fn stalled_surface(logical: SurfaceTargetRect, rounded: bool) -> RenderableSurface {
    let mut surface = solid_test_surface(3, 6, 5, 12, 10, BODY);
    let mut pixels = vec![BODY; 120];
    pixels[..36].fill(HEADER);
    pixels[84..].fill(FOOTER);
    if rounded {
        for corner in [0, 11, 108, 119] {
            pixels[corner] = 0;
        }
    }
    surface.buffer = shm_buffer(12, 10, pixels);
    surface.visual_clip = Some(
        SurfaceVisualAperture::for_root_window_preview(
            (6, 5),
            BufferSize::new(12, 10).unwrap(),
            (0, 0, 0, 0),
            logical,
        )
        .with_edge_fill(if rounded { 2 } else { 0 }, 0),
    );
    surface
}

fn compose(surface: &RenderableSurface) -> Vec<u32> {
    let mut frame = vec![0; (SIZE.0 * SIZE.1) as usize];
    DesktopSceneRenderer::default().compose(
        &mut frame,
        SIZE.0,
        SIZE.1,
        std::slice::from_ref(surface),
        DesktopVisualState::default(),
    );
    frame
}

/// The row of the 12x10 content nearest to output row `y`.
fn expected_row(y: i32) -> u32 {
    match (y - 5).clamp(0, 9) {
        0..3 => HEADER,
        3..7 => BODY,
        _ => FOOTER,
    }
}

#[test]
fn every_grown_edge_is_filled_from_the_content_next_to_it() {
    for logical in [
        SurfaceTargetRect::new(6, 5, 17, 10),
        SurfaceTargetRect::new(1, 5, 17, 10),
        SurfaceTargetRect::new(6, 5, 12, 14),
        SurfaceTargetRect::new(6, 1, 12, 14),
        SurfaceTargetRect::new(1, 5, 17, 14),
        // Narrower but taller: only the bottom is filled.
        SurfaceTargetRect::new(6, 5, 8, 14),
        // As much wider as the buffer itself.
        SurfaceTargetRect::new(0, 5, 24, 10),
    ] {
        for rounded in [false, true] {
            let surface = stalled_surface(logical, rounded);
            let frame = compose(&surface);
            for y in 0..SIZE.1 as i32 {
                for x in 0..SIZE.0 as i32 {
                    let inside = x >= logical.x()
                        && x < logical.right()
                        && y >= logical.y()
                        && y < logical.bottom();
                    // A rounded corner between two edges that stayed put is
                    // still the window's corner.
                    let corner = rounded && [6, 17].contains(&x) && [5, 14].contains(&y);
                    let pixel = frame[(y * SIZE.0 as i32 + x) as usize];
                    if !inside {
                        assert_eq!(pixel, OUTPUT_BACKGROUND, "{logical:?} {x},{y}");
                    } else if !corner || pixel != OUTPUT_BACKGROUND {
                        assert_eq!(pixel, expected_row(y), "{logical:?} {rounded} {x},{y}");
                    }
                }
            }
        }
    }
}

#[test]
fn rounded_corners_are_closed_only_where_the_window_grew() {
    let frame = compose(&stalled_surface(SurfaceTargetRect::new(6, 5, 17, 10), true));
    let at = |x: usize, y: usize| frame[y * SIZE.0 as usize + x];
    assert_eq!((at(17, 5), at(17, 14)), (HEADER, FOOTER));
    assert_eq!(
        (at(6, 5), at(6, 14)),
        (OUTPUT_BACKGROUND, OUTPUT_BACKGROUND)
    );
}

#[test]
fn fill_covers_the_target_once_at_any_output_scale() {
    for (logical, scale) in [
        (SurfaceTargetRect::new(1, 5, 17, 14), 1.0),
        (SurfaceTargetRect::new(1, 5, 17, 14), 1.25),
        (SurfaceTargetRect::new(6, 1, 17, 14), 1.5),
        (SurfaceTargetRect::new(6, 1, 17, 14), 2.0),
    ] {
        let surface = stalled_surface(logical, false);
        let elements = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), scale);
        let plans = elements[0].content_regions();
        let (_, target) = elements[0].edge_fill_targets().expect("a grown frame");
        for y in target.y()..target.bottom() {
            for x in target.x()..target.right() {
                let covering = plans
                    .iter()
                    .filter(|plan| {
                        let rect = plan.content_target;
                        x >= rect.x() && x < rect.right() && y >= rect.y() && y < rect.bottom()
                    })
                    .count();
                assert_eq!(covering, 1, "{logical:?} at {scale}: {x},{y}");
            }
        }
    }
}

#[test]
fn a_covered_frame_is_not_filled_and_the_fill_takes_no_input() {
    let same = stalled_surface(SurfaceTargetRect::new(6, 5, 12, 10), true);
    let smaller = stalled_surface(SurfaceTargetRect::new(6, 5, 7, 6), true);
    for surface in [&same, &smaller] {
        let elements = render_scene_elements_for_surfaces(std::slice::from_ref(surface), 1.0);
        assert_eq!(elements[0].edge_fill_targets(), None);
        assert!(
            elements[0]
                .content_regions()
                .iter()
                .all(|plan| !plan.edge_fill)
        );
    }

    let grown = stalled_surface(SurfaceTargetRect::new(6, 5, 17, 10), false);
    assert!(surface_local_point_at_origin(&grown, (6, 5), 17.0, 8.0).is_some());
    assert_eq!(
        surface_local_point_at_origin(&grown, (6, 5), 20.0, 8.0),
        None
    );
}

#[test]
fn damaged_edge_pixels_repaint_the_fill() {
    let surface = stalled_surface(SurfaceTargetRect::new(6, 5, 17, 10), false);
    let elements = render_scene_elements_for_surfaces(std::slice::from_ref(&surface), 1.0);
    let damage = elements[0].output_damage_targets_for_buffer_rect(SurfaceDamageRect {
        x: 10,
        y: 4,
        width: 2,
        height: 1,
    });
    assert!(
        damage.contains(&SurfaceTargetRect::new(18, 5, 5, 10)),
        "{damage:?}"
    );
}
