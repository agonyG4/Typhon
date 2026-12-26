use super::*;
use oblivion_one::compositor::{OwnCompositorServer, ResizeMorphSample, WindowId};

const OUTPUT: (u32, u32) = (320, 200);
const OLD_RECT: (i32, i32, u32, u32) = (40, 30, 80, 100);
const NEW_RECT: (i32, i32, u32, u32) = (40, 30, 200, 100);
const OLD_COLOR: u32 = 0xffff_0000;
const NEW_COLOR: u32 = 0xff00_00ff;
const BACKGROUND: [u8; 4] = [8, 10, 14, 255];

struct MorphScene {
    output: (u32, u32),
    harness: GlesEffectTestHarness,
    server: OwnCompositorServer,
    buffer_ids: BufferIdAllocator,
}

impl MorphScene {
    fn new(name: &str) -> Self {
        Self::with_output(name, OUTPUT)
    }

    fn with_output(name: &str, output: (u32, u32)) -> Self {
        let mut harness = GlesEffectTestHarness::new(output.0, output.1);
        harness.install_texture_backed_output();
        let socket_name = format!("typhon-resize-morph-{name}-{}", std::process::id());
        Self {
            output,
            harness,
            server: OwnCompositorServer::bind_cpu_composition(&socket_name)
                .expect("test compositor binds"),
            buffer_ids: BufferIdAllocator::default(),
        }
    }

    fn window(
        &mut self,
        (x, y, width, height): (i32, i32, u32, u32),
        color: u32,
    ) -> RenderableSurface {
        let mut window =
            lifecycle_test_surface(900, 0, 0, width, height, color, &mut self.buffer_ids);
        window.placement = SurfacePlacement::absolute_root_at(x, y);
        window
    }

    /// A window in a GPU buffer the client can destroy: the renderer's import
    /// lives only as long as some surface still holds that buffer.
    fn gpu_window(&mut self, geometry: (i32, i32, u32, u32), color: [u8; 4]) -> RenderableSurface {
        let mut window = self.window(geometry, 0);
        let identity = self.buffer_ids.allocate().expect("buffer identity");
        let handle = DmabufBufferHandle::new(
            BufferSize::new(geometry.2, geometry.3).expect("window size"),
            DrmFormat::Xrgb8888,
            vec![DmabufPlane::new(
                std::fs::File::open("/dev/null").expect("fd").into(),
                DmabufPlaneDescriptor {
                    plane_index: 0,
                    offset: 0,
                    stride: geometry.2 * 4,
                    modifier: DrmModifier::LINEAR,
                },
            )],
        )
        .expect("DMA-BUF metadata");
        let gl = &self.harness.gl;
        let texture = unsafe {
            let texture = gl.create_texture().expect("texture");
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                1,
                1,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&color)),
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            texture
        };
        self.harness
            .renderer
            .resources
            .test_insert_dmabuf_registry_texture(
                DmabufImageKey::from_handle(identity.id(), &handle),
                texture,
                identity.downgrade(),
            );
        window.buffer = CommittedSurfaceBuffer::dmabuf_handle(identity, handle);
        window
    }

    fn draw(&mut self, window: &RenderableSurface, morph: Option<ResizeMorphSample>) -> Vec<u8> {
        let window_id = WindowId::from_raw(1).expect("window id");
        self.server.install_native_frame_test_scene(
            vec![window.clone()],
            &[(window.surface_id, window_id)],
            None,
        );
        let mut resolved = crate::native_output::ResolvedNativeFrameScene::from_server_at(
            &self.server,
            AnimationTime::from_nanos(0),
        );
        resolved.surfaces = std::borrow::Cow::Owned(vec![window.clone()]);
        resolved.window_corners.clear();
        resolved.window_shadow_style = None;
        resolved.resize_morphs = morph.into_iter().collect();
        let input_state = crate::native_output::NativeInputState::new(self.output.0, self.output.1);
        let mut frame_renderer = crate::native_output::NativeFrameRenderer::default();
        let request = frame_renderer.egl_scene_draw_request(
            self.output.0,
            self.output.1,
            &resolved,
            &self.server,
            &input_state,
            crate::native_output::NativeCursorRenderMode::Hardware,
            Some(OutputDamage::Full),
        );
        let target = EglOutputRenderTarget {
            framebuffer: self
                .harness
                .test_output_framebuffer
                .expect("output framebuffer"),
            sampleable_texture: self.harness.test_output_texture,
            width: self.output.0,
            height: self.output.1,
            buffer_age: BufferAge::Unsupported,
            framebuffer_origin: OutputFramebufferOrigin::BottomLeft,
        };
        self.harness
            .renderer
            .draw_scene_to_target(&self.harness.egl, self.harness.display, target, request)
            .expect("frame draws");
        self.harness.renderer.bind_active_output_framebuffer();
        read_effect_test_pixels(&self.harness.gl, self.output.0, self.output.1)
    }

    fn morph_quads(&self) -> usize {
        self.harness
            .renderer
            .scene_state
            .commands
            .iter()
            .filter(|command| matches!(command.layer, EglDrawLayer::ResizeMorph(_)))
            .count()
    }
}

fn rect((x, y, width, height): (i32, i32, u32, u32)) -> PresentationRect {
    PresentationRect::new(
        f64::from(x),
        f64::from(y),
        f64::from(width),
        f64::from(height),
    )
    .expect("test rect")
}

fn sample(id: u64, progress: f32, presented: (i32, i32, u32, u32)) -> ResizeMorphSample {
    ResizeMorphSample {
        id,
        root_surface_id: 900,
        progress,
        presented_rect: rect(presented),
        source_rect: rect(OLD_RECT),
        target_size: (f64::from(NEW_RECT.2), f64::from(NEW_RECT.3)),
    }
}

/// Output pixel with the origin at the top left.
fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let index = (((OUTPUT.1 - 1 - y) * OUTPUT.0 + x) * 4) as usize;
    pixels[index..index + 4].try_into().expect("pixel")
}

#[test]
fn a_resized_window_dissolves_from_its_old_content_into_the_new_one() {
    let mut scene = MorphScene::new("dissolve");
    let old = scene.window(OLD_RECT, OLD_COLOR);
    let new = scene.window(NEW_RECT, NEW_COLOR);
    scene.draw(&old, None);

    // The first frame shows the old window although the new buffer is in.
    let mut start = new.clone();
    start.render_target_size = BufferSize::new(OLD_RECT.2, OLD_RECT.3);
    let pixels = scene.draw(&start, Some(sample(1, 0.0, OLD_RECT)));
    assert_eq!(scene.morph_quads(), 1);
    assert_eq!(pixel(&pixels, 80, 80), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 41, 31), [255, 0, 0, 255]);
    assert_eq!(pixel(&pixels, 130, 80), BACKGROUND);

    let pixels = scene.draw(&new, Some(sample(1, 0.46, NEW_RECT)));
    let [red, _, blue, alpha] = pixel(&pixels, 140, 80);
    assert!(red > 40 && blue > 40, "both contents show: {red} {blue}");
    assert_eq!(alpha, 255);
    assert_eq!(pixel(&pixels, 250, 80), BACKGROUND);

    let pixels = scene.draw(&new, Some(sample(1, 0.95, NEW_RECT)));
    assert_eq!(scene.morph_quads(), 1);
    assert_eq!(pixel(&pixels, 140, 80), [0, 0, 255, 255]);

    // The last frame is the window itself, and nothing is kept afterwards.
    let pixels = scene.draw(&new, Some(sample(1, 1.0, NEW_RECT)));
    assert_eq!(scene.morph_quads(), 0);
    assert_eq!(pixel(&pixels, 140, 80), [0, 0, 255, 255]);
    scene.draw(&new, None);
    assert!(!scene.harness.renderer.resources.resize_morphs.is_active());
}

#[test]
fn a_window_resized_again_starts_from_what_was_on_screen() {
    let mut scene = MorphScene::new("retarget");
    let old = scene.window(OLD_RECT, OLD_COLOR);
    let new = scene.window(NEW_RECT, NEW_COLOR);
    scene.draw(&old, None);
    let shown = scene.draw(&new, Some(sample(1, 0.46, NEW_RECT)));
    let expected = pixel(&shown, 140, 80);
    assert!(expected[0] > 40 && expected[2] > 40, "{expected:?}");

    let third = scene.window(NEW_RECT, 0xff00_ff00);
    let mut again = sample(2, 0.0, NEW_RECT);
    again.source_rect = rect(NEW_RECT);
    let pixels = scene.draw(&third, Some(again));
    let actual = pixel(&pixels, 140, 80);
    for channel in 0..4 {
        assert!(
            actual[channel].abs_diff(expected[channel]) <= 2,
            "{actual:?} continues {expected:?}"
        );
    }
}

#[test]
fn a_window_whose_old_buffer_the_client_destroyed_still_dissolves() {
    let mut scene = MorphScene::new("destroyed");
    let old = scene.gpu_window(OLD_RECT, [255, 0, 0, 255]);
    let pixels = scene.draw(&old, None);
    assert_eq!(pixel(&pixels, 80, 80), [255, 0, 0, 255]);

    // Toolkits destroy the old buffer before they commit the new size.
    drop(old);
    let new = scene.window(NEW_RECT, NEW_COLOR);
    let mut start = new.clone();
    start.render_target_size = BufferSize::new(OLD_RECT.2, OLD_RECT.3);
    let pixels = scene.draw(&start, Some(sample(1, 0.0, OLD_RECT)));
    assert_eq!(scene.morph_quads(), 1);
    assert_eq!(pixel(&pixels, 80, 80), [255, 0, 0, 255]);
    let pixels = scene.draw(&new, Some(sample(1, 0.46, NEW_RECT)));
    let [red, _, blue, _] = pixel(&pixels, 140, 80);
    assert!(red > 40 && blue > 40, "both contents show: {red} {blue}");
}

#[test]
fn a_window_that_was_not_on_screen_is_drawn_directly() {
    let mut scene = MorphScene::new("unseen");
    let new = scene.window(NEW_RECT, NEW_COLOR);
    let pixels = scene.draw(&new, Some(sample(1, 0.46, NEW_RECT)));
    assert_eq!(scene.morph_quads(), 0);
    assert_eq!(pixel(&pixels, 140, 80), [0, 0, 255, 255]);
}
