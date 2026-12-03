//! ext-image-capture-source-v1 (output sources) and ext-image-copy-capture-v1.
//!
//! Capture frames ride the wlr-screencopy pipeline (`ScreencopyPending`):
//! wl_shm buffers are filled by the private re-render capture, DMA-BUFs are
//! blitted from the composited display frame and answered on its render
//! fence. The first frame of a session is copied at once; later frames wait
//! for scene or (with `paint_cursors`) pointer damage since the session's
//! previous copy.
//!
//! Toplevel sources (ext-foreign-toplevel-list handles) are rendered alone
//! through the window-preview path. Atomic GLES supports DMA-BUF destinations;
//! other backends retain the SHM path. Constraints follow the window size.
//!
//! Cursor sessions report enter/leave/position/hotspot; their image capture
//! session is stopped at once because cursor images are not exported.

use std::sync::Mutex;

use wayland_protocols::ext::image_capture_source::v1::server::{
    ext_foreign_toplevel_image_capture_source_manager_v1, ext_image_capture_source_v1,
    ext_output_image_capture_source_manager_v1,
};
use wayland_protocols::ext::image_copy_capture::v1::server::{
    ext_image_copy_capture_cursor_session_v1, ext_image_copy_capture_frame_v1,
    ext_image_copy_capture_manager_v1, ext_image_copy_capture_session_v1,
};
use wayland_server::{
    WEnum,
    protocol::{wl_buffer, wl_shm},
};

use super::screencopy::{
    ScreencopyFrame, ScreencopySource, ScreencopyTarget, capture_target_for_buffer,
};
use super::window_preview::MAX_WINDOW_PREVIEW_EDGE;
use super::*;

const DRM_FORMAT_XRGB8888: u32 = 0x3432_5258;
const DRM_FORMAT_ARGB8888: u32 = 0x3432_5241;
const FRACTIONAL_SCALE_DENOMINATOR: f64 = 120.0;

/// What an `ext_image_capture_source_v1` captures. `None` for a source made
/// from an output or toplevel that is gone; its sessions are stopped at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImageCaptureSourceData {
    Output(Option<OutputId>),
    /// Rendered alone through the window-preview path.
    Toplevel(Option<WindowId>),
}

/// The capture source is gone for good.
struct SourceGone;

#[derive(Debug)]
struct CaptureSession {
    resource: ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
    client_id: ClientId,
    target: ImageCaptureSourceData,
    paint_cursors: bool,
    stopped: bool,
    frame: Option<ObjectId>,
    constraints: Option<(u32, u32)>,
}

#[derive(Debug)]
struct CursorSession {
    resource: ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
    client_id: ClientId,
    target: ImageCaptureSourceData,
    has_capture_session: bool,
    /// Last position sent while the cursor was inside the output.
    inside: Option<(i32, i32)>,
}

#[derive(Debug, Default)]
pub(super) struct ImageCopyCaptureState {
    sessions: HashMap<ObjectId, CaptureSession>,
    cursor_sessions: HashMap<ObjectId, CursorSession>,
}

#[derive(Debug)]
pub(super) struct CaptureFrameData {
    session: ObjectId,
    state: Mutex<CaptureFrameState>,
}

#[derive(Debug, Default)]
struct CaptureFrameState {
    buffer: Option<wl_buffer::WlBuffer>,
    captured: bool,
}

pub(super) fn register_image_copy_capture_globals(display: &DisplayHandle) {
    display.create_global::<
        CompositorState,
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        _,
    >(protocols::versions::EXT_OUTPUT_IMAGE_CAPTURE_SOURCE_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
        _,
    >(protocols::versions::EXT_IMAGE_COPY_CAPTURE_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        _,
    >(
        protocols::versions::EXT_FOREIGN_TOPLEVEL_IMAGE_CAPTURE_SOURCE_MANAGER_V1,
        (),
    );
}

impl CompositorState {
    fn ext_capture_output_is_current(&self, output_id: Option<OutputId>) -> bool {
        output_id.is_some_and(|output_id| self.logical_output_ids.contains(&output_id))
    }

    /// Buffer size of a capture source right now. `Ok(None)` while a
    /// toplevel has no presentable content yet.
    fn ext_capture_size(
        &self,
        target: ImageCaptureSourceData,
    ) -> Result<Option<(u32, u32)>, SourceGone> {
        match target {
            ImageCaptureSourceData::Output(output_id) => {
                if !self.ext_capture_output_is_current(output_id) {
                    return Err(SourceGone);
                }
                Ok(Some((self.output_size.width, self.output_size.height)))
            }
            ImageCaptureSourceData::Toplevel(None) => Err(SourceGone),
            ImageCaptureSourceData::Toplevel(Some(window_id)) => {
                if self.window(window_id).is_none() || self.logical_output_ids.is_empty() {
                    return Err(SourceGone);
                }
                // A locked session never exposes window content.
                if self.session_lock.hides_content() {
                    return Ok(None);
                }
                // The runtime renders previews no larger than the output.
                let max_width = MAX_WINDOW_PREVIEW_EDGE.min(self.output_size.width.max(1));
                let max_height = MAX_WINDOW_PREVIEW_EDGE.min(self.output_size.height.max(1));
                match self.window_preview_source(window_id, max_width, max_height) {
                    Ok(source) => Ok(Some((source.width, source.height))),
                    Err("window_gone") => Err(SourceGone),
                    Err(_) => Ok(None),
                }
            }
        }
    }

    /// Sends the current buffer constraints to `session` when they changed;
    /// stops it when its source is gone.
    fn send_ext_capture_constraints(&mut self, session_id: &ObjectId) {
        let Some(session) = self.image_copy_capture.sessions.get(session_id) else {
            return;
        };
        if session.stopped {
            return;
        }
        let target = session.target;
        let size = match self.ext_capture_size(target) {
            Ok(Some(size)) => size,
            Ok(None) => return,
            Err(SourceGone) => {
                self.stop_ext_capture_session(session_id);
                return;
            }
        };
        let device = self.dmabuf_main_device;
        let Some(session) = self.image_copy_capture.sessions.get_mut(session_id) else {
            return;
        };
        if session.constraints == Some(size) {
            return;
        }
        session.constraints = Some(size);
        let resource = &session.resource;
        resource.buffer_size(size.0, size.1);
        resource.shm_format(wl_shm::Format::Xrgb8888);
        resource.shm_format(wl_shm::Format::Argb8888);
        let formats = match target {
            ImageCaptureSourceData::Output(_) => self.gpu_protocol_capabilities.dmabuf_formats(),
            ImageCaptureSourceData::Toplevel(_) => &self.window_capture_dmabuf_formats,
        };
        if device != 0 && !formats.is_empty() {
            resource.dmabuf_device(device.to_ne_bytes().to_vec());
            for fourcc in [DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888] {
                let modifiers: Vec<u8> = formats
                    .iter()
                    .filter(|format| format.fourcc == fourcc)
                    .flat_map(|format| format.modifier.to_ne_bytes())
                    .collect();
                if !modifiers.is_empty() {
                    resource.dmabuf_format(fourcc, modifiers);
                }
            }
        }
        resource.done();
    }

    pub(super) fn ext_capture_frame_is_current(
        &self,
        session_id: &ObjectId,
        frame_id: &ObjectId,
    ) -> bool {
        self.image_copy_capture
            .sessions
            .get(session_id)
            .is_some_and(|session| {
                !session.stopped
                    && session.resource.is_alive()
                    && session.frame.as_ref() == Some(frame_id)
            })
    }

    pub(in crate::compositor) fn has_live_toplevel_capture_for_window(
        &self,
        window_id: WindowId,
    ) -> bool {
        self.image_copy_capture.sessions.values().any(|session| {
            !session.stopped && session.resource.is_alive()
                && matches!(session.target, ImageCaptureSourceData::Toplevel(Some(id)) if id == window_id)
        })
    }

    pub(in crate::compositor) fn has_ext_toplevel_capture_sessions(&self) -> bool {
        self.image_copy_capture.sessions.values().any(|session| {
            !session.stopped && matches!(session.target, ImageCaptureSourceData::Toplevel(_))
        })
    }

    /// Toplevel set or content changed: toplevel sessions get new
    /// constraints, or `stopped` once their window is gone.
    pub(in crate::compositor) fn refresh_ext_toplevel_capture_sessions(
        &mut self,
        _snapshots: &std::collections::BTreeMap<
            WindowId,
            super::toplevel_publication::AstreaToplevelSnapshot,
        >,
    ) {
        let sessions: Vec<ObjectId> = self
            .image_copy_capture
            .sessions
            .iter()
            .filter(|(_, session)| matches!(session.target, ImageCaptureSourceData::Toplevel(_)))
            .map(|(id, _)| id.clone())
            .collect();
        for session_id in sessions {
            self.send_ext_capture_constraints(&session_id);
        }
    }

    fn stop_ext_capture_session(&mut self, session_id: &ObjectId) {
        let mut toplevel_stopped = false;
        if let Some(session) = self.image_copy_capture.sessions.get_mut(session_id)
            && !session.stopped
        {
            session.stopped = true;
            session.resource.stopped();
            toplevel_stopped = matches!(session.target, ImageCaptureSourceData::Toplevel(_));
        }
        self.forget_screencopy_session(session_id);
        if toplevel_stopped {
            self.refresh_frame_work_visibility();
        }
    }

    pub(super) fn stop_ext_capture_sessions_for_output(&mut self, output_id: OutputId) {
        let stopped: Vec<ObjectId> = self
            .image_copy_capture
            .sessions
            .iter()
            .filter(|(_, session)| {
                session.target == ImageCaptureSourceData::Output(Some(output_id))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for session_id in stopped {
            self.stop_ext_capture_session(&session_id);
        }
        for cursor in self.image_copy_capture.cursor_sessions.values_mut() {
            if cursor.target == ImageCaptureSourceData::Output(Some(output_id))
                && cursor.inside.take().is_some()
            {
                cursor.resource.leave();
            }
        }
    }

    /// The native output changed size: live sessions get new constraints.
    pub(in crate::compositor) fn refresh_ext_capture_constraints(&mut self) {
        let sessions: Vec<ObjectId> = self.image_copy_capture.sessions.keys().cloned().collect();
        for session_id in sessions {
            self.send_ext_capture_constraints(&session_id);
        }
    }

    pub(super) fn clear_ext_capture_client(&mut self, client_id: &ClientId) {
        self.image_copy_capture
            .sessions
            .retain(|_, session| session.client_id != *client_id);
        self.image_copy_capture
            .cursor_sessions
            .retain(|_, session| session.client_id != *client_id);
    }

    /// Pointer moved: cursor sessions get enter/position/leave.
    pub(in crate::compositor) fn update_ext_capture_cursor_sessions(&mut self) {
        if self.image_copy_capture.cursor_sessions.is_empty() {
            return;
        }
        let scale = f64::from(self.output_scale.preferred_scale()) / FRACTIONAL_SCALE_DENOMINATOR;
        let size = self.output_size;
        let x = (self.last_pointer_x * scale).floor();
        let y = (self.last_pointer_y * scale).floor();
        let inside =
            x >= 0.0 && y >= 0.0 && x < f64::from(size.width) && y < f64::from(size.height);
        let position = (x as i32, y as i32);
        let current: Vec<OutputId> = self.logical_output_ids.iter().copied().collect();
        for cursor in self.image_copy_capture.cursor_sessions.values_mut() {
            // Toplevel cursor sessions report nothing: positions would have
            // to follow the window, which is not tracked here.
            let live = matches!(
                cursor.target,
                ImageCaptureSourceData::Output(Some(output_id)) if current.contains(&output_id)
            );
            match (cursor.inside, inside && live) {
                (None, true) => {
                    cursor.resource.enter();
                    cursor.resource.hotspot(0, 0);
                    cursor.resource.position(position.0, position.1);
                    cursor.inside = Some(position);
                }
                (Some(last), true) if last != position => {
                    cursor.resource.position(position.0, position.1);
                    cursor.inside = Some(position);
                }
                (Some(_), false) => {
                    cursor.resource.leave();
                    cursor.inside = None;
                }
                _ => {}
            }
        }
    }

    fn create_ext_capture_session(
        &mut self,
        client: &Client,
        session: New<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1>,
        target: ImageCaptureSourceData,
        paint_cursors: bool,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let resource = data_init.init(session, ());
        let session_id = resource.id();
        self.image_copy_capture.sessions.insert(
            session_id.clone(),
            CaptureSession {
                resource,
                client_id: client.id(),
                target,
                paint_cursors,
                stopped: false,
                frame: None,
                constraints: None,
            },
        );
        self.send_ext_capture_constraints(&session_id);
        if matches!(target, ImageCaptureSourceData::Toplevel(_)) {
            self.refresh_frame_work_visibility();
        }
    }

    fn capture_ext_frame(
        &mut self,
        client: &Client,
        frame: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        session_id: &ObjectId,
        buffer: wl_buffer::WlBuffer,
    ) {
        let Some(session) = self.image_copy_capture.sessions.get(session_id) else {
            frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
            return;
        };
        let target = session.target;
        let paint_cursors = session.paint_cursors;
        let constraints = session.constraints;
        if session.stopped {
            frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
            return;
        }
        let size = match self.ext_capture_size(target) {
            Ok(Some(size)) => size,
            Ok(None) => {
                frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Unknown);
                return;
            }
            Err(SourceGone) => {
                frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                self.stop_ext_capture_session(session_id);
                return;
            }
        };
        if constraints != Some(size) {
            self.send_ext_capture_constraints(session_id);
            frame.failed(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
            return;
        }
        let (output_id, toplevel) = match target {
            ImageCaptureSourceData::Output(Some(output_id)) => (output_id, None),
            ImageCaptureSourceData::Toplevel(Some(window_id)) => {
                let Some(output_id) = self.logical_output_ids.iter().next().copied() else {
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                    return;
                };
                (output_id, Some(window_id))
            }
            _ => {
                frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                return;
            }
        };
        let target_buffer = capture_target_for_buffer(&buffer, size.0, size.1).filter(|target| {
            if toplevel.is_none() {
                return true;
            }
            match target {
                ScreencopyTarget::Shm(_) => true,
                ScreencopyTarget::Dmabuf { handle, .. } => {
                    self.dmabuf_main_device != 0
                        && handle.planes().iter().all(|plane| {
                            self.window_capture_dmabuf_formats.contains(
                                &super::gpu_protocol_capabilities::GpuFormat::new(
                                    handle.format().as_fourcc(),
                                    plane.descriptor().modifier.0,
                                ),
                            )
                        })
                }
            }
        });
        let Some(target_buffer) = target_buffer else {
            frame.failed(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
            return;
        };
        self.queue_ext_capture(
            ScreencopyFrame::Ext {
                frame: frame.clone(),
                session: session_id.clone(),
            },
            client.id(),
            target_buffer,
            ScreencopySource {
                output_id,
                overlay_cursor: paint_cursors && toplevel.is_none(),
                output_size: super::output::OutputSize::new(size.0, size.1),
                region: None,
                toplevel,
            },
        );
    }

    fn drop_ext_capture_frame(&mut self, frame_id: &ObjectId, session_id: &ObjectId) {
        self.remove_screencopy_frame_id(frame_id);
        if let Some(session) = self.image_copy_capture.sessions.get_mut(session_id)
            && session.frame.as_ref() == Some(frame_id)
        {
            session.frame = None;
        }
    }
}

impl
    GlobalDispatch<
        ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        (),
    > for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<
            ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        >,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            let output_id = state.output_id_for_binding(&output);
            data_init.init(source, ImageCaptureSourceData::Output(output_id));
        }
    }
}

impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ImageCaptureSourceData>
    for CompositorState
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &ImageCaptureSourceData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

fn source_target(
    source: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
) -> ImageCaptureSourceData {
    source
        .data::<ImageCaptureSourceData>()
        .copied()
        .unwrap_or(ImageCaptureSourceData::Output(None))
}

impl
    GlobalDispatch<
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        (),
    > for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<
            ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        >,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl
    Dispatch<
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        (),
    > for CompositorState
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let window_id = toplevel_handle
                .data::<super::ext_foreign_toplevel::ExtToplevelHandleData>()
                .map(|data| data.window_id)
                .filter(|window_id| {
                    toplevel_handle.is_alive() && state.window(*window_id).is_some()
                });
            data_init.init(source, ImageCaptureSourceData::Toplevel(window_id));
        }
    }
}

impl Dispatch<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let options = match options {
                    WEnum::Value(options) => options,
                    WEnum::Unknown(_) => {
                        data_init.init(session, ());
                        state.post_protocol_error(
                            client,
                            resource,
                            ext_image_copy_capture_manager_v1::Error::InvalidOption,
                            "unknown ext_image_copy_capture options",
                        );
                        return;
                    }
                };
                let paint_cursors =
                    options.contains(ext_image_copy_capture_manager_v1::Options::PaintCursors);
                state.create_ext_capture_session(
                    client,
                    session,
                    source_target(&source),
                    paint_cursors,
                    data_init,
                );
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source,
                pointer: _,
            } => {
                let resource = data_init.init(session, ());
                state.image_copy_capture.cursor_sessions.insert(
                    resource.id(),
                    CursorSession {
                        resource,
                        client_id: client.id(),
                        target: source_target(&source),
                        has_capture_session: false,
                        inside: None,
                    },
                );
                state.update_ext_capture_cursor_sessions();
            }
            ext_image_copy_capture_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                let session_id = resource.id();
                let frame = data_init.init(
                    frame,
                    CaptureFrameData {
                        session: session_id.clone(),
                        state: Mutex::new(CaptureFrameState::default()),
                    },
                );
                let Some(session) = state.image_copy_capture.sessions.get_mut(&session_id) else {
                    return;
                };
                if session.frame.is_some() {
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_image_copy_capture_session_v1::Error::DuplicateFrame,
                        "create_frame sent before destroying the previous frame",
                    );
                    return;
                }
                session.frame = Some(frame.id());
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {
                state.forget_ext_capture_session(&resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        _data: &(),
    ) {
        state.forget_ext_capture_session(&resource.id());
    }
}

impl CompositorState {
    fn forget_ext_capture_session(&mut self, session_id: &ObjectId) {
        if let Some(session) = self.image_copy_capture.sessions.remove(session_id) {
            self.forget_screencopy_session(session_id);
            if matches!(session.target, ImageCaptureSourceData::Toplevel(_)) {
                self.refresh_frame_work_visibility();
            }
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, CaptureFrameData>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &CaptureFrameData,
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let already_captured = |state: &mut Self| {
            state.post_protocol_error(
                client,
                resource,
                ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                "ext_image_copy_capture_frame_v1 was already captured",
            );
        };
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                let mut frame = data.state.lock().unwrap_or_else(|e| e.into_inner());
                if frame.captured {
                    drop(frame);
                    already_captured(state);
                    return;
                }
                frame.buffer = Some(buffer);
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if data
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .captured
                {
                    already_captured(state);
                    return;
                }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                        "ext_image_copy_capture_frame_v1 damage is out of range",
                    );
                }
            }
            ext_image_copy_capture_frame_v1::Request::Capture => {
                let buffer = {
                    let mut frame = data.state.lock().unwrap_or_else(|e| e.into_inner());
                    if frame.captured {
                        None
                    } else {
                        frame.captured = true;
                        Some(frame.buffer.clone())
                    }
                };
                match buffer {
                    None => already_captured(state),
                    Some(None) => state.post_protocol_error(
                        client,
                        resource,
                        ext_image_copy_capture_frame_v1::Error::NoBuffer,
                        "capture sent without attach_buffer",
                    ),
                    Some(Some(buffer)) => {
                        state.capture_ext_frame(client, resource, &data.session, buffer);
                    }
                }
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {
                state.drop_ext_capture_frame(&resource.id(), &data.session);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        data: &CaptureFrameData,
    ) {
        state.drop_ext_capture_frame(&resource.id(), &data.session);
    }
}

impl Dispatch<ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } => {
                let Some(cursor) = state
                    .image_copy_capture
                    .cursor_sessions
                    .get_mut(&resource.id())
                else {
                    data_init.init(session, ());
                    return;
                };
                if cursor.has_capture_session {
                    data_init.init(session, ());
                    state.post_protocol_error(
                        client,
                        resource,
                        ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                        "get_capture_session sent twice",
                    );
                    return;
                }
                cursor.has_capture_session = true;
                // Cursor images are not exported: the image session is
                // stopped right away; position metadata keeps flowing.
                state.create_ext_capture_session(
                    client,
                    session,
                    ImageCaptureSourceData::Output(None),
                    false,
                    data_init,
                );
            }
            ext_image_copy_capture_cursor_session_v1::Request::Destroy => {
                state
                    .image_copy_capture
                    .cursor_sessions
                    .remove(&resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
        _data: &(),
    ) {
        state
            .image_copy_capture
            .cursor_sessions
            .remove(&resource.id());
    }
}
