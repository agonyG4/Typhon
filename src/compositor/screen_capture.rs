use crate::astrea_screen_capture::server::{
    astrea_screen_capture_manager_v1, astrea_screen_capture_v1,
};
use rustc_hash::FxHashMap as HashMap;

use super::screencopy::ScreencopyPending;
use super::window_preview::{LEGACY_MAX_WINDOW_PREVIEW_EDGE, MAX_WINDOW_PREVIEW_EDGE};
use super::*;

#[derive(Debug, Clone)]
pub struct AstreaScreenCapturePending {
    pub capture: astrea_screen_capture_v1::AstreaScreenCaptureV1,
    pub output_id: OutputId,
    pub window_preview: Option<WindowPreviewTarget>,
}

/// A capture request the runtime must satisfy with a rendered frame.
#[derive(Debug)]
pub enum ScreenCaptureRequest {
    Astrea(AstreaScreenCapturePending),
    Screencopy(ScreencopyPending),
}

impl ScreenCaptureRequest {
    pub fn window_preview_target(&self) -> Option<WindowPreviewTarget> {
        match self {
            Self::Astrea(pending) => pending.window_preview,
            Self::Screencopy(pending) => pending.window_preview_target(),
        }
    }

    pub fn is_current(&self, server: &OwnCompositorServer) -> bool {
        match self {
            Self::Astrea(pending) => pending.capture.is_alive(),
            Self::Screencopy(pending) => pending.is_current(&server.state),
        }
    }

    pub fn dmabuf_target(&self) -> Option<(&crate::render_backend::buffer::DmabufBufferHandle,
        &crate::render_backend::buffer::BufferIdentity)> {
        match self {
            Self::Screencopy(pending) => pending.dmabuf_target(),
            Self::Astrea(_) => None,
        }
    }

    pub fn deliver_gpu_copy(self) {
        match self {
            Self::Screencopy(pending) if pending.dmabuf_target().is_some() => pending.deliver_gpu_copy(None),
            other => other.fail("render_failed"),
        }
    }

    pub fn set_window_preview_size(&mut self, width: u32, height: u32, window: (u32, u32)) {
        if let Self::Astrea(pending) = self
            && let Some(target) = &mut pending.window_preview
        {
            target.image_size = Some((width, height));
            target.window_size = Some(window);
        }
    }
    pub fn output_id(&self) -> OutputId {
        match self {
            Self::Astrea(pending) => pending.output_id,
            Self::Screencopy(pending) => pending.output_id(),
        }
    }

    pub fn overlay_cursor(&self) -> bool {
        match self {
            Self::Astrea(_) => false,
            Self::Screencopy(pending) => pending.overlay_cursor(),
        }
    }

    pub fn fail(&self, reason: &str) {
        match self {
            Self::Astrea(pending) => pending.capture.failed(reason.to_string()),
            Self::Screencopy(pending) => pending.fail(),
        }
    }
}

impl GlobalDispatch<astrea_screen_capture_manager_v1::AstreaScreenCaptureManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<astrea_screen_capture_manager_v1::AstreaScreenCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        !crate::compositor::security_context::client_is_sandboxed(&client)
    }
}

impl Dispatch<astrea_screen_capture_manager_v1::AstreaScreenCaptureManagerV1, ()>
    for CompositorState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &astrea_screen_capture_manager_v1::AstreaScreenCaptureManagerV1,
        request: astrea_screen_capture_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            astrea_screen_capture_manager_v1::Request::Destroy => {}
            astrea_screen_capture_manager_v1::Request::CaptureOutput { capture, output } => {
                let client_id = client.id();
                let capture = data_init.init(capture, ());
                if !state.astrea_shell_mutation_allowed(client) {
                    state.post_protocol_error(
                        client,
                        resource,
                        astrea_screen_capture_manager_v1::Error::Unauthorized,
                        "client is not an authorized Astrea shell client",
                    );
                    return;
                }
                if state.session_lock.hides_content(){
                    capture.failed("session_locked".to_string());
                    return;
                }
                let Some(output_id) = state.output_id_for_binding(&output) else {
                    state.post_protocol_error(
                        client,
                        resource,
                        astrea_screen_capture_manager_v1::Error::InvalidOutput,
                        "capture output is not a current wl_output resource",
                    );
                    return;
                };
                if state.astrea_screen_captures.contains_key(&client_id) {
                    capture.failed("busy".to_string());
                    return;
                }
                state.astrea_screen_captures.insert(
                    client_id.clone(),
                    AstreaScreenCapturePending {
                        capture,
                        output_id,
                        window_preview: None,
                    },
                );
            }
            astrea_screen_capture_manager_v1::Request::CaptureWindow {
                capture,
                window_id,
                max_width,
                max_height,
            } => {
                let capture = data_init.init(capture, ());
                if !state.astrea_shell_mutation_allowed(client) {
                    state.post_protocol_error(
                        client,
                        resource,
                        astrea_screen_capture_manager_v1::Error::Unauthorized,
                        "client is not an authorized Astrea shell client",
                    );
                    return;
                }
                if state.session_lock.hides_content(){
                    capture.failed("session_locked".to_string());
                    return;
                }
                let max_edge = if resource.version() >= 3 {
                    MAX_WINDOW_PREVIEW_EDGE
                } else {
                    LEGACY_MAX_WINDOW_PREVIEW_EDGE
                };
                if !(1..=max_edge).contains(&max_width) || !(1..=max_edge).contains(&max_height) {
                    capture.failed("invalid_size".to_string());
                    return;
                }
                let Some(window_id) = window_id
                    .parse::<u64>()
                    .ok()
                    .and_then(WindowId::from_raw)
                    .filter(|id| state.window(*id).is_some())
                else {
                    capture.failed("window_gone".to_string());
                    return;
                };
                let Some(output_id) = state.logical_output_ids.iter().next().copied() else {
                    capture.failed("output_gone".to_string());
                    return;
                };
                if state.astrea_screen_captures.contains_key(&client.id()) {
                    capture.failed("busy".to_string());
                    return;
                }
                state.astrea_screen_captures.insert(
                    client.id(),
                    AstreaScreenCapturePending {
                        capture,
                        output_id,
                        window_preview: Some(WindowPreviewTarget {
                            window_id,
                            max_width,
                            max_height,
                            image_size: None,
                            window_size: None,
                        }),
                    },
                );
            }
        }
    }
}

impl Dispatch<astrea_screen_capture_v1::AstreaScreenCaptureV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &astrea_screen_capture_v1::AstreaScreenCaptureV1,
        request: astrea_screen_capture_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, astrea_screen_capture_v1::Request::Destroy) {
            state.remove_astrea_screen_capture(resource);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &astrea_screen_capture_v1::AstreaScreenCaptureV1,
        _data: &(),
    ) {
        state.remove_astrea_screen_capture(resource);
    }
}

impl CompositorState {
    pub(in crate::compositor) fn output_id_for_binding(
        &self,
        output: &wl_output::WlOutput,
    ) -> Option<OutputId> {
        let object_id = output.id();
        self.output_resources
            .iter()
            .find(|binding| {
                binding.resource.id() == object_id
                    && binding.resource.is_alive()
                    && self.logical_output_ids.contains(&binding.output_id)
            })
            .map(|binding| binding.output_id)
    }

    pub(in crate::compositor) fn logical_output_is_current(&self, output_id: OutputId) -> bool {
        self.logical_output_ids.contains(&output_id)
    }

    pub(in crate::compositor) fn has_pending_screen_capture(&self) -> bool {
        !self.astrea_screen_captures.is_empty() || self.has_ready_screencopy()
    }

    pub(in crate::compositor) fn take_pending_screen_capture(
        &mut self,
    ) -> Option<ScreenCaptureRequest> {
        if let Some(client_id) = self.astrea_screen_captures.keys().next().cloned() {
            return self
                .astrea_screen_captures
                .remove(&client_id)
                .map(ScreenCaptureRequest::Astrea);
        }
        self.take_ready_screencopy()
            .map(ScreenCaptureRequest::Screencopy)
    }

    pub(in crate::compositor) fn remove_astrea_screen_capture(
        &mut self,
        resource: &astrea_screen_capture_v1::AstreaScreenCaptureV1,
    ) {
        self.astrea_screen_captures.retain(|_, pending| {
            pending.capture.id().protocol_id() != resource.id().protocol_id()
                || !pending.capture.id().same_client_as(&resource.id())
        });
    }

    pub(in crate::compositor) fn clear_astrea_screen_capture_client(
        &mut self,
        client_id: &ClientId,
    ) {
        self.astrea_screen_captures.remove(client_id);
    }

    #[allow(dead_code)]
    pub(in crate::compositor) fn fail_astrea_screen_captures_for_output(
        &mut self,
        output_id: OutputId,
        reason: &str,
    ) {
        // ClientId is the compositor's exact authenticated identity key; it is
        // intentionally retained as the pending-capture map key.
        #[allow(clippy::mutable_key_type)]
        let mut failed = HashMap::default();
        std::mem::swap(&mut failed, &mut self.astrea_screen_captures);
        for (client_id, pending) in failed {
            if pending.output_id == output_id {
                pending.capture.failed(reason.to_string());
            } else {
                self.astrea_screen_captures.insert(client_id, pending);
            }
        }
    }
}

impl OwnCompositorServer {
    pub fn has_pending_screen_capture(&self) -> bool {
        self.state.has_pending_screen_capture()
    }

    pub fn take_pending_screen_capture(&mut self) -> Option<ScreenCaptureRequest> {
        self.state.take_pending_screen_capture()
    }

    pub fn screen_capture_output_is_current(&self, output_id: OutputId) -> bool {
        self.state.logical_output_is_current(output_id)
    }
}
