use super::*;

#[test]
fn presentation_opacity_scales_all_premultiplied_rgba_channels() {
    let pixel = [200, 100, 50, 128];
    assert_eq!(scale_premultiplied_rgba(pixel, 1.0), pixel);
    assert_eq!(scale_premultiplied_rgba(pixel, 0.5), [100, 50, 25, 64]);
    assert_eq!(scale_premultiplied_rgba(pixel, 0.0), [0, 0, 0, 0]);
}

#[test]
fn presentation_opacity_scales_all_premultiplied_argb_channels() {
    let pixel = 0x80_64_32_10;
    assert_eq!(scale_premultiplied_argb(pixel, 1.0), pixel);
    assert_eq!(scale_premultiplied_argb(pixel, 0.5), 0x40_32_19_08);
    assert_eq!(scale_premultiplied_argb(pixel, 0.0), 0);
}

#[test]
fn zero_presentation_opacity_is_a_source_over_no_op() {
    let destination = 0xff_20_40_60;
    let source = scale_premultiplied_argb(0x80_64_32_10, 0.0);
    assert_eq!(
        blend_premultiplied_argb_over_opaque(source, destination),
        destination
    );
}

#[test]
fn absolute_root_origins_are_stable_when_renderable_stack_order_changes() {
    let first = absolute_test_surface(701, 72, 72);
    let second = absolute_test_surface(702, 104, 104);
    let initial = surface_origins(&[first.clone(), second.clone()]);
    let reordered = surface_origins(&[second, first]);

    assert_eq!(initial, vec![(72, 72), (104, 104)]);
    assert_eq!(reordered, vec![(104, 104), (72, 72)]);
}
