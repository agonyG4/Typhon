use super::*;

/// A 4x4 content whose rows differ, shown in a 7x6 frame.
#[test]
fn real_gles_stretches_the_edge_pixels_of_a_stalled_client() {
    const ROWS: [[u8; 4]; 4] = [
        [200, 0, 0, 255],
        [0, 200, 0, 255],
        [0, 0, 200, 255],
        [90, 90, 90, 255],
    ];
    let mut harness = GlesEffectTestHarness::new(8, 8);
    let layer = EglDrawLayer::SolidRgba(rgba_to_pixel([1, 2, 3, 255]));
    let texels: Vec<u8> = ROWS.iter().flat_map(|row| row.repeat(4)).collect();
    let texture = create_effect_test_texture(&harness.gl, 4, 4, &texels);
    harness
        .renderer
        .resources
        .test_install_decoration_texture(layer, texture);

    let mut surface = test_shm_surface(RenderableSurfaceDamage::full());
    (surface.width, surface.height) = (4, 4);
    surface.placement = SurfacePlacement::absolute_root_at(0, 0);
    let size = BufferSize::new(4, 4).unwrap();
    surface.buffer = CommittedSurfaceBuffer::shm_snapshot(
        BufferIdAllocator::default().allocate().unwrap(),
        size,
        vec![0xff00_0000; 16],
    );
    let aperture = compositor::SurfaceVisualAperture::for_root_window_preview(
        (0, 0),
        size,
        (0, 0, 0, 0),
        compositor::SurfaceTargetRect::new(0, 0, 7, 6),
    )
    .with_edge_fill(1, 0);
    let scene = &mut harness.renderer.scene_state;
    scene.vertices.clear();
    scene.commands.clear();
    push_egl_surface_commands(
        &mut scene.vertices,
        &mut scene.commands,
        8,
        8,
        &surface,
        compositor::SurfaceRenderSpaceAssignment {
            target: compositor::SurfaceTargetRect::new(0, 0, 4, 4),
            visual_clip: Some(aperture),
        },
        OutputFramebufferOrigin::TopLeftScanout,
        None,
    );
    for command in &mut scene.commands {
        command.layer = layer;
    }
    scene.presentation_opacities = vec![1.0; scene.commands.len()];
    scene.current_framebuffer_origin = OutputFramebufferOrigin::TopLeftScanout;
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(0.0, 0.0, 0.0, 0.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    harness
        .renderer
        .draw_command_batch_with_visibility_and_range(true, None, false, None, false)
        .expect("filled frame draws");
    let pixels = read_effect_test_pixels(&harness.gl, 8, 8);
    for y in 0..8 {
        for x in 0..8 {
            // With a corner of one pixel, the strips beside the first and last
            // rows take the color of the row next to them, as do the corners
            // below the opaque content.
            let expected = match (x, y) {
                (7.., _) | (_, 6..) => [0; 4],
                (4.., 0) => ROWS[1],
                (4.., 3..) => ROWS[2],
                (_, y) => ROWS[y.min(3) as usize],
            };
            assert_effect_test_pixel(&pixels, 8, x, y, expected);
        }
    }
    unsafe { harness.gl.delete_texture(texture) };
}
