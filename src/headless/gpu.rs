use std::{io, path::Path};

use oblivion_one::compositor::{OutputPosition, OwnCompositorServer, ScreencopyPending};

use crate::{
    egl_renderer::{CaptureCursorOverlay, OutputDamage},
    native_output::{
        KeyboardRepeatConfig, NativeCursorRenderMode, NativeFrameRenderer,
        NativeInputConstraintSettlementPoint, NativeInputState, NativePointerConstraintBackend,
        PointerMotionSample, ResolvedNativeFrameScene, VirtualOutputRenderer,
        gpu_screencopy::{GpuScreencopyInflight, ScreencopyBlitRegion},
        process_native_pointer_constraint_backend_requests,
        screen_capture::{CaptureDimensions, deliver_screen_capture_payload},
    },
};

pub(super) struct GpuSession {
    renderer: VirtualOutputRenderer,
    scene_renderer: NativeFrameRenderer,
    input: NativeInputState,
    pointer_backend: NativePointerConstraintBackend,
    size: (u32, u32),
    frame_id: u64,
    copies: GpuScreencopyInflight<ScreencopyPending>,
}

impl GpuSession {
    pub(super) fn new(
        node: &Path,
        (width, height): (u32, u32),
        server: &mut OwnCompositorServer,
    ) -> io::Result<Self> {
        Ok(Self {
            renderer: VirtualOutputRenderer::new(node, width, height, server)?,
            scene_renderer: NativeFrameRenderer::default(),
            input: NativeInputState::new_with_repeat_config(
                width,
                height,
                KeyboardRepeatConfig::default(),
            ),
            size: (width, height),
            pointer_backend: NativePointerConstraintBackend::new(),
            frame_id: 0,
            copies: GpuScreencopyInflight::default(),
        })
    }

    pub(super) fn settle_pointer(
        &mut self,
        server: &mut OwnCompositorServer,
        pointer: &mut (f64, f64),
    ) -> super::AppResult<()> {
        (self.input.cursor_x, self.input.cursor_y) = *pointer;
        process_native_pointer_constraint_backend_requests(
            server,
            &mut self.pointer_backend,
            &mut self.input,
            NativeCursorRenderMode::Hardware,
            NativeInputConstraintSettlementPoint::BeforeInputEpoch,
            false,
        )?;
        *pointer = (self.input.cursor_x, self.input.cursor_y);
        Ok(())
    }

    pub(super) fn move_pointer(
        &mut self,
        server: &mut OwnCompositorServer,
        pointer: &mut (f64, f64),
        sample: PointerMotionSample,
    ) {
        let effect = self.input.handle_pointer_motion(sample);
        *pointer = (self.input.cursor_x, self.input.cursor_y);
        server.send_pointer_motion_sample(oblivion_one::compositor::PointerMotionSample {
            timestamp_usec: sample.timestamp_usec,
            absolute: effect.pointer_motion.map(|(x, y)| OutputPosition { x, y }),
            relative: effect.relative_motion.map(Into::into),
        });
    }

    pub(super) fn present(
        &mut self,
        server: &mut OwnCompositorServer,
        pointer: (f64, f64),
    ) -> super::AppResult<()> {
        let mut targets = Vec::new();
        for pending in server.take_ready_gpu_screencopies() {
            let (x, y, width, height) = pending.physical_region();
            let region = ScreencopyBlitRegion {
                x,
                y,
                width,
                height,
            };
            let Some((buffer, identity)) = pending.dmabuf_target() else {
                pending.fail();
                continue;
            };
            if !server.screen_capture_output_is_current(pending.output_id())
                || !region.fits_within(self.size.0, self.size.1)
            {
                pending.fail();
                continue;
            }
            let (buffer, identity) = (buffer.clone(), identity.downgrade());
            let Some(ticket)=server.capture_ticket() else {pending.fail();continue;};
            let overlay = pending.overlay_cursor();
            targets.push(
                self.copies
                    .admit(pending, buffer, identity, region, overlay, Some(ticket)),
            );
        }
        (self.input.cursor_x, self.input.cursor_y) = pointer;
        let scene = ResolvedNativeFrameScene::from_server(server);
        let mut request = self.scene_renderer.egl_scene_draw_request(
            self.size.0,
            self.size.1,
            &scene,
            server,
            &self.input,
            NativeCursorRenderMode::Hardware,
            Some(OutputDamage::Full),
        );
        if self.input.cursor_visible() && targets.iter().any(|target| target.overlay_cursor()) {
            request.capture_cursor = Some(server.client_cursor_render_state().map_or(
                CaptureCursorOverlay::Theme {
                    x: pointer.0.round() as i32,
                    y: pointer.1.round() as i32,
                },
                CaptureCursorOverlay::Client,
            ));
        }
        self.frame_id += 1;
        let result = self.renderer.render(request, &mut targets, self.frame_id);
        drop(targets);
        let now = super::monotonic_ns();
        self.copies.note_presented(self.frame_id, now, now);
        self.copies.settle(now);
        if let Some(mut pending) = server.take_pending_screen_capture() {
            let result = if let Some(target) = pending.window_preview_target() {
                server
                    .window_preview_source(
                        target.window_id,
                        target.max_width.min(self.size.0),
                        target.max_height.min(self.size.1),
                    )
                    .map_err(io::Error::other)
                    .and_then(|source| {
                        let size = (source.width, source.height);
                        pending.set_window_preview_size(
                            size.0,
                            size.1,
                            (source.window_width, source.window_height),
                        );
                        let scene = ResolvedNativeFrameScene::for_window_preview(server, source);
                        self.capture_scene(server, &scene, size, false)
                            .and_then(|pixels| {
                                Ok((pixels, CaptureDimensions::checked(size.0, size.1)?))
                            })
                    })
            } else if server.screen_capture_output_is_current(pending.output_id()) {
                self.capture_output(server, pointer, pending.overlay_cursor())
                    .and_then(|pixels| {
                        Ok((
                            pixels,
                            CaptureDimensions::checked(self.size.0, self.size.1)?,
                        ))
                    })
            } else {
                Err(io::Error::other("invalid capture output"))
            };
            match result {
                Ok((pixels, dimensions)) => {
                    deliver_screen_capture_payload(pending, &pixels, dimensions)
                }
                Err(error) => {
                    eprintln!("headless: capture failed: {error}");
                    pending.fail("render_failed");
                }
            }
        }
        result?;
        Ok(())
    }

    pub(super) fn capture_output(
        &mut self,
        server: &OwnCompositorServer,
        pointer: (f64, f64),
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        (self.input.cursor_x, self.input.cursor_y) = pointer;
        let scene = ResolvedNativeFrameScene::from_server(server);
        self.capture_scene(server, &scene, self.size, include_cursor)
    }

    fn capture_scene(
        &mut self,
        server: &OwnCompositorServer,
        scene: &ResolvedNativeFrameScene<'_>,
        size: (u32, u32),
        include_cursor: bool,
    ) -> io::Result<Vec<u8>> {
        let cursor_mode = NativeCursorRenderMode::Hardware.for_capture(
            include_cursor,
            server.client_cursor_render_state().is_some(),
        );
        let request = self.scene_renderer.egl_scene_draw_request(
            size.0,
            size.1,
            scene,
            server,
            &self.input,
            cursor_mode,
            Some(OutputDamage::Full),
        );
        self.renderer.capture(request, include_cursor)
    }
}
