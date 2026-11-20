//! zwp_pointer_gestures_v1 (version 3): touchpad swipe, pinch and hold
//! gestures from libinput, forwarded to the client under the pointer.
//!
//! The recipient set is frozen at `begin` (the gesture objects of the client
//! whose surface has pointer focus), so a gesture always ends where it began
//! even if focus moves mid-gesture.

use wayland_protocols::wp::pointer_gestures::zv1::server::{
    zwp_pointer_gesture_hold_v1, zwp_pointer_gesture_pinch_v1, zwp_pointer_gesture_swipe_v1,
    zwp_pointer_gestures_v1,
};

use super::input::wayland_event_time_from_usec;
use super::*;

#[derive(Debug, Clone)]
enum GestureResource {
    Swipe(zwp_pointer_gesture_swipe_v1::ZwpPointerGestureSwipeV1),
    Pinch(zwp_pointer_gesture_pinch_v1::ZwpPointerGesturePinchV1),
    Hold(zwp_pointer_gesture_hold_v1::ZwpPointerGestureHoldV1),
}

impl GestureResource {
    fn id(&self) -> ObjectId {
        match self {
            Self::Swipe(resource) => resource.id(),
            Self::Pinch(resource) => resource.id(),
            Self::Hold(resource) => resource.id(),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Swipe(resource) => resource.is_alive(),
            Self::Pinch(resource) => resource.is_alive(),
            Self::Hold(resource) => resource.is_alive(),
        }
    }

    const fn kind(&self) -> GestureKind {
        match self {
            Self::Swipe(_) => GestureKind::Swipe,
            Self::Pinch(_) => GestureKind::Pinch,
            Self::Hold(_) => GestureKind::Hold,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Debug)]
struct GestureBinding {
    resource: GestureResource,
    pointer: wl_pointer::WlPointer,
}

#[derive(Debug, Default)]
pub(super) struct PointerGestureState {
    bindings: Vec<GestureBinding>,
    /// Recipients of the gesture in progress, per kind.
    swipe: Option<Vec<GestureResource>>,
    pinch: Option<Vec<GestureResource>>,
    hold: Option<Vec<GestureResource>>,
}

impl PointerGestureState {
    fn active_mut(&mut self, kind: GestureKind) -> &mut Option<Vec<GestureResource>> {
        match kind {
            GestureKind::Swipe => &mut self.swipe,
            GestureKind::Pinch => &mut self.pinch,
            GestureKind::Hold => &mut self.hold,
        }
    }

    fn add(&mut self, resource: GestureResource, pointer: wl_pointer::WlPointer) {
        self.bindings.push(GestureBinding { resource, pointer });
    }

    fn remove(&mut self, id: &ObjectId) {
        self.bindings.retain(|binding| binding.resource.id() != *id);
        for active in [&mut self.swipe, &mut self.pinch, &mut self.hold]
            .into_iter()
            .flatten()
        {
            active.retain(|resource| resource.id() != *id);
        }
    }
}

pub(super) fn register_pointer_gestures_global(display: &DisplayHandle) {
    display.create_global::<CompositorState, zwp_pointer_gestures_v1::ZwpPointerGesturesV1, _>(
        protocols::versions::ZWP_POINTER_GESTURES_V1,
        (),
    );
}

impl CompositorState {
    /// Surface that receives pointer events right now, with pointer focus
    /// established on it (as `wl_pointer.axis` does).
    fn gesture_target_surface(&mut self) -> Option<wl_surface::WlSurface> {
        if self.workspace_overview_owns_input() {
            return None;
        }
        if self.wayland_pointer_dnd_routing_active() {
            return None;
        }
        if let Some(surface) = self.locked_pointer_input_surface() {
            self.ensure_pointer_focus(&surface);
            return Some(surface);
        }
        if let Some(surface) = self.implicit_pointer_grab_surface("surface-destroyed") {
            return Some(surface);
        }
        let target = self.pointer_target_at(self.last_pointer_x, self.last_pointer_y)?;
        if !self.pointer_target_allowed_by_popup_grab(&target) {
            return None;
        }
        self.ensure_pointer_focus(&target.surface);
        self.send_pointer_enter_if_needed(&target);
        Some(target.surface)
    }

    fn begin_pointer_gesture(
        &mut self,
        kind: GestureKind,
        timestamp_usec: u64,
        fingers: u32,
    ) {
        self.pointer_gestures
            .bindings
            .retain(|binding| binding.resource.is_alive() && binding.pointer.is_alive());
        let surface = self.gesture_target_surface();
        let recipients: Vec<GestureResource> = surface
            .as_ref()
            .map(|surface| {
                self.pointer_gestures
                    .bindings
                    .iter()
                    .filter(|binding| {
                        binding.resource.kind() == kind
                            && resource_belongs_to_surface_client(&binding.pointer, surface)
                    })
                    .map(|binding| binding.resource.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(surface) = surface.filter(|_| !recipients.is_empty()) {
            let serial = self.next_configure_serial();
            let time = wayland_event_time_from_usec(timestamp_usec);
            for recipient in &recipients {
                match recipient {
                    GestureResource::Swipe(resource) => {
                        resource.begin(serial, time, &surface, fingers);
                    }
                    GestureResource::Pinch(resource) => {
                        resource.begin(serial, time, &surface, fingers);
                    }
                    GestureResource::Hold(resource) => {
                        resource.begin(serial, time, &surface, fingers);
                    }
                }
            }
        }
        *self.pointer_gestures.active_mut(kind) = Some(recipients);
    }

    fn end_pointer_gesture(&mut self, kind: GestureKind, timestamp_usec: u64, cancelled: bool) {
        let Some(recipients) = self.pointer_gestures.active_mut(kind).take() else {
            return;
        };
        if recipients.is_empty() {
            return;
        }
        let serial = self.next_configure_serial();
        let time = wayland_event_time_from_usec(timestamp_usec);
        let cancelled = i32::from(cancelled);
        for recipient in recipients.iter().filter(|recipient| recipient.is_alive()) {
            match recipient {
                GestureResource::Swipe(resource) => resource.end(serial, time, cancelled),
                GestureResource::Pinch(resource) => resource.end(serial, time, cancelled),
                GestureResource::Hold(resource) => resource.end(serial, time, cancelled),
            }
        }
    }

    pub(in crate::compositor) fn send_pointer_gesture(&mut self, event: PointerGestureEvent) {
        match event {
            PointerGestureEvent::SwipeBegin {
                timestamp_usec,
                fingers,
            } => self.begin_pointer_gesture(GestureKind::Swipe, timestamp_usec, fingers),
            PointerGestureEvent::PinchBegin {
                timestamp_usec,
                fingers,
            } => self.begin_pointer_gesture(GestureKind::Pinch, timestamp_usec, fingers),
            PointerGestureEvent::HoldBegin {
                timestamp_usec,
                fingers,
            } => self.begin_pointer_gesture(GestureKind::Hold, timestamp_usec, fingers),
            PointerGestureEvent::SwipeUpdate {
                timestamp_usec,
                dx,
                dy,
            } => {
                let time = wayland_event_time_from_usec(timestamp_usec);
                for recipient in self.pointer_gestures.swipe.iter().flatten() {
                    if let GestureResource::Swipe(resource) = recipient
                        && resource.is_alive()
                    {
                        resource.update(time, dx, dy);
                    }
                }
            }
            PointerGestureEvent::PinchUpdate {
                timestamp_usec,
                dx,
                dy,
                scale,
                rotation,
            } => {
                let time = wayland_event_time_from_usec(timestamp_usec);
                for recipient in self.pointer_gestures.pinch.iter().flatten() {
                    if let GestureResource::Pinch(resource) = recipient
                        && resource.is_alive()
                    {
                        resource.update(time, dx, dy, scale, rotation);
                    }
                }
            }
            PointerGestureEvent::SwipeEnd {
                timestamp_usec,
                cancelled,
            } => self.end_pointer_gesture(GestureKind::Swipe, timestamp_usec, cancelled),
            PointerGestureEvent::PinchEnd {
                timestamp_usec,
                cancelled,
            } => self.end_pointer_gesture(GestureKind::Pinch, timestamp_usec, cancelled),
            PointerGestureEvent::HoldEnd {
                timestamp_usec,
                cancelled,
            } => self.end_pointer_gesture(GestureKind::Hold, timestamp_usec, cancelled),
        }
    }
}

impl GlobalDispatch<zwp_pointer_gestures_v1::ZwpPointerGesturesV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<zwp_pointer_gestures_v1::ZwpPointerGesturesV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<zwp_pointer_gestures_v1::ZwpPointerGesturesV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        request: zwp_pointer_gestures_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_pointer_gestures_v1::Request::GetSwipeGesture { id, pointer } => {
                let resource = data_init.init(id, ());
                state
                    .pointer_gestures
                    .add(GestureResource::Swipe(resource), pointer);
            }
            zwp_pointer_gestures_v1::Request::GetPinchGesture { id, pointer } => {
                let resource = data_init.init(id, ());
                state
                    .pointer_gestures
                    .add(GestureResource::Pinch(resource), pointer);
            }
            zwp_pointer_gestures_v1::Request::GetHoldGesture { id, pointer } => {
                let resource = data_init.init(id, ());
                state
                    .pointer_gestures
                    .add(GestureResource::Hold(resource), pointer);
            }
            zwp_pointer_gestures_v1::Request::Release => {}
            _ => {}
        }
    }
}

macro_rules! gesture_object_dispatch {
    ($module:ident, $interface:ident) => {
        impl Dispatch<$module::$interface, ()> for CompositorState {
            fn request(
                state: &mut Self,
                _client: &Client,
                resource: &$module::$interface,
                _request: $module::Request,
                _data: &(),
                _handle: &DisplayHandle,
                _data_init: &mut DataInit<'_, Self>,
            ) {
                // Destroy is the only request.
                state.pointer_gestures.remove(&resource.id());
            }

            fn destroyed(
                state: &mut Self,
                _client: ClientId,
                resource: &$module::$interface,
                _data: &(),
            ) {
                state.pointer_gestures.remove(&resource.id());
            }
        }
    };
}

gesture_object_dispatch!(zwp_pointer_gesture_swipe_v1, ZwpPointerGestureSwipeV1);
gesture_object_dispatch!(zwp_pointer_gesture_pinch_v1, ZwpPointerGesturePinchV1);
gesture_object_dispatch!(zwp_pointer_gesture_hold_v1, ZwpPointerGestureHoldV1);
