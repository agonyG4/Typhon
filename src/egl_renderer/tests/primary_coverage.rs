use super::*;
use crate::egl_renderer::primary_coverage::PrimaryCoverage;
use oblivion_one::native::kms::{AtomicOverlayUpdate, AtomicPlaneGeometry, FramebufferId, PlaneId};

#[test]
fn split_primary_renderer_omits_exact_pixels_and_reconstructs_on_reuse() {
    let (width, height) = (32, 24);
    let mut harness = GlesEffectTestHarness::new_with_partial_repaint(width, height);
    harness.install_texture_backed_output();
    let mut buffer_ids = BufferIdAllocator::default();
    let surface = lifecycle_test_surface(630, 0, 0, width, height, 0xff22_6688, &mut buffer_ids);
    let mut server = oblivion_one::compositor::OwnCompositorServer::bind_cpu_composition(
        &format!("typhon-split-primary-egl-{}", std::process::id()),
    ).expect("test server");
    server.install_native_frame_test_scene(vec![surface], &[], None);
    let resolved = crate::native_output::ResolvedNativeFrameScene::from_server_at(
        &server, AnimationTime::from_nanos(0));
    let input = crate::native_output::NativeInputState::new(width, height);
    let mut frame_renderer = crate::native_output::NativeFrameRenderer::default();
    let target = EglOutputRenderTarget {
        framebuffer: harness.test_output_framebuffer.unwrap(),
        sampleable_texture: harness.test_output_texture,
        width, height, buffer_age: BufferAge::Value(1),
        framebuffer_origin: OutputFramebufferOrigin::TopLeftScanout,
    };
    let request = frame_renderer.egl_scene_draw_request(width,height,&resolved,&server,&input,
        crate::native_output::NativeCursorRenderMode::Hardware,Some(OutputDamage::Full));
    let reference = harness.renderer.draw_scene_to_target(&harness.egl,harness.display,target,request).unwrap();
    let EglFrameOutcome::Rendered { commit, .. } = reference else { panic!("expected full reference render") };
    harness.renderer.commit_presented(commit, OutputDamage::Full);
    harness.renderer.bind_active_output_framebuffer();
    let expected = read_effect_test_pixels(&harness.gl,width,height);
    // Fill the target with a sentinel before the split render. The entire
    // excluded rectangle must retain it; every other pixel must match full.
    unsafe {
        harness.gl.disable(glow::SCISSOR_TEST);
        harness.gl.clear_color(1.0, 0.0, 1.0, 1.0);
        harness.gl.clear(glow::COLOR_BUFFER_BIT);
    }
    let coverage = PrimaryCoverage::split(width,height,&[AtomicOverlayUpdate::Attach {
        plane_id: PlaneId::new(8).unwrap(), framebuffer: FramebufferId::new(70).unwrap(),
        geometry: AtomicPlaneGeometry::window_at(8,6,16,12).unwrap(),
    }]).unwrap();
    let request = frame_renderer.egl_scene_draw_request(width,height,&resolved,&server,&input,
        crate::native_output::NativeCursorRenderMode::Hardware,Some(OutputDamage::Empty));
    let split = harness.renderer.draw_scene_to_target_with_coverage(&harness.egl,harness.display,EglOutputRenderTarget { buffer_age: BufferAge::Value(0), ..target },request,coverage).unwrap();
    let EglFrameOutcome::Rendered { commit, .. } = split else { panic!("expected split render") };
    assert!(!commit.primary_is_complete());
    assert_eq!(commit.repaint_plan().repair_damage.pixels(width,height),Some(u64::from(width*height-16*12)));
    harness.renderer.bind_active_output_framebuffer();
    let pixels = read_effect_test_pixels(&harness.gl,width,height);
    for y in 0..height {
        for x in 0..width {
            let start = ((y*width+x)*4) as usize;
            let actual = &pixels[start..start+4];
            let reference = &expected[start..start+4];
            if (8..24).contains(&x) && (6..18).contains(&y) {
                assert_eq!(actual, &[255,0,255,255], "excluded pixel {x},{y}");
            } else {
                assert_eq!(actual, reference, "composed pixel {x},{y}");
            }
        }
    }
    harness.renderer.commit_presented(commit, OutputDamage::Empty);
    let make_coverage = |x,fb| PrimaryCoverage::split(width,height,&[AtomicOverlayUpdate::Attach {
        plane_id: PlaneId::new(8).unwrap(), framebuffer: FramebufferId::new(fb).unwrap(),
        geometry: AtomicPlaneGeometry::window_at(x,6,16,12).unwrap(),
    }]).unwrap();
    // Same holes, new overlay buffer: no primary draw is necessary.
    let request = frame_renderer.egl_scene_draw_request(width,height,&resolved,&server,&input,
        crate::native_output::NativeCursorRenderMode::Hardware,Some(OutputDamage::Empty));
    let EglFrameOutcome::Rendered { commit, .. } =
        harness.renderer.draw_scene_to_target_with_coverage(&harness.egl,harness.display,target,request,make_coverage(8,71)).unwrap()
    else { panic!("zero-repair split still needs commit ownership") };
    assert!(!commit.primary_is_complete());
    assert_eq!(commit.repaint_plan().repair_damage, OutputDamage::Empty);
    harness.renderer.bind_active_output_framebuffer();
    assert_eq!(read_effect_test_pixels(&harness.gl,width,height),pixels);
    harness.renderer.commit_presented(commit,OutputDamage::Empty);
    // Move the covered rectangle. Only the formerly omitted strip needs
    // repair, even with zero logical damage.
    let request = frame_renderer.egl_scene_draw_request(width,height,&resolved,&server,&input,
        crate::native_output::NativeCursorRenderMode::Hardware,Some(OutputDamage::Empty));
    let EglFrameOutcome::Rendered { commit, .. } =
        harness.renderer.draw_scene_to_target_with_coverage(&harness.egl,harness.display,target,request,make_coverage(12,72)).unwrap()
    else { panic!("moving coverage requires a commit") };
    assert_eq!(commit.repaint_plan().repair_damage.pixels(width,height),Some(48));
    harness.renderer.bind_active_output_framebuffer();
    let moved = read_effect_test_pixels(&harness.gl,width,height);
    for y in 0..height { for x in 0..width {
        let start=((y*width+x)*4) as usize;
        let actual=&moved[start..start+4];
        if !(12..28).contains(&x) || !(6..18).contains(&y) {
            assert_eq!(actual,&expected[start..start+4],"exposed pixel {x},{y}");
        }
    }}
    harness.renderer.discard_rendered(commit);
    // A valid-looking buffer age and empty logical damage must not permit
    // reuse of the incomplete primary as a complete image.
    let request = frame_renderer.egl_scene_draw_request(width,height,&resolved,&server,&input,
        crate::native_output::NativeCursorRenderMode::Hardware,Some(OutputDamage::Empty));
    let restored = harness.renderer.draw_scene_to_target(&harness.egl,harness.display,target,request).unwrap();
    let EglFrameOutcome::Rendered { commit, .. } = restored else { panic!("missing full reconstruction") };
    assert!(commit.primary_is_complete());
    harness.renderer.bind_active_output_framebuffer();
    assert_eq!(read_effect_test_pixels(&harness.gl,width,height), expected);
}
