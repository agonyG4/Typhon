//! `xdg_toplevel_drag_manager_v1`: a toplevel follows the pointer during a
//! drag-and-drop (tearing a browser tab out into its own window). The window
//! is placed at the pointer minus the attach offset, measured from its xdg
//! window geometry, and stays where the drag ends. It never becomes the drop
//! target of its own drag.

use wayland_protocols::xdg::toplevel_drag::v1::server::{
    xdg_toplevel_drag_manager_v1, xdg_toplevel_drag_v1,
};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AttachedToplevel {
    surface_id: u32,
    x_offset: i32,
    y_offset: i32,
}

#[derive(Debug)]
struct ToplevelDragRecord {
    resource: xdg_toplevel_drag_v1::XdgToplevelDragV1,
    source: ObjectId,
    attached: Option<AttachedToplevel>,
}

#[derive(Debug, Default)]
pub(super) struct ToplevelDragState {
    drags: Vec<ToplevelDragRecord>,
}

pub(super) fn register_toplevel_drag_global(display: &DisplayHandle) {
    display.create_global::<CompositorState, xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, _>(
        protocols::versions::XDG_TOPLEVEL_DRAG_MANAGER_V1,
        (),
    );
}

impl CompositorState {
    fn active_drag_source_id(&self) -> Option<ObjectId> {
        self.active_drag
            .as_ref()
            .filter(|active| active.phase == DragSessionPhase::Dragging)?
            .origin
            .wayland_source()
            .map(Resource::id)
    }

    /// The toplevel attached to the drag in progress, while it is mapped.
    fn active_toplevel_drag(&self) -> Option<AttachedToplevel> {
        if self.toplevel_drag.drags.is_empty() {
            return None;
        }
        let source = self.active_drag_source_id()?;
        self.toplevel_drag
            .drags
            .iter()
            .find(|drag| drag.source == source)?
            .attached
            .filter(|attached| self.toplevel_surfaces.contains_key(&attached.surface_id))
    }

    /// Root surface of the window being dragged, which takes no pointer
    /// input (and so is never the drop target) during the drag.
    pub(in crate::compositor) fn toplevel_drag_window_root(&self) -> Option<u32> {
        self.active_toplevel_drag()
            .map(|attached| attached.surface_id)
    }

    /// Move the dragged window under the pointer.
    pub(in crate::compositor) fn update_toplevel_drag_position(&mut self) {
        let Some(attached) = self.active_toplevel_drag() else {
            return;
        };
        let placement = self.surface_placement(attached.surface_id);
        if placement.parent_surface_id.is_some() {
            return;
        }
        let (geometry_x, geometry_y) = self
            .effective_xdg_window_geometry(attached.surface_id)
            .map(|effective| (effective.geometry.x, effective.geometry.y))
            .unwrap_or_default();
        let x = (self.last_pointer_x.round() as i32)
            .saturating_sub(attached.x_offset)
            .saturating_sub(geometry_x);
        let y = (self.last_pointer_y.round() as i32)
            .saturating_sub(attached.y_offset)
            .saturating_sub(geometry_y);
        if placement.local_x == x && placement.local_y == y {
            return;
        }
        self.set_surface_placement_with_cause(
            attached.surface_id,
            SurfacePlacement {
                local_x: x,
                local_y: y,
                ..placement
            },
            RenderGenerationCause::WindowMove,
        );
    }

    fn remove_toplevel_drag(&mut self, id: &ObjectId) {
        self.toplevel_drag
            .drags
            .retain(|drag| drag.resource.id() != *id);
    }
}

impl GlobalDispatch<xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, ()>
    for CompositorState
{
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_toplevel_drag_manager_v1::XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } = request
        else {
            return;
        };
        let drag = data_init.init(id, ());
        let source = data_source.id();
        state
            .toplevel_drag
            .drags
            .retain(|drag| drag.resource.is_alive());
        if state
            .toplevel_drag
            .drags
            .iter()
            .any(|drag| drag.source == source)
        {
            state.post_protocol_error_deferred(
                client,
                resource,
                xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                "data source already used for a toplevel drag",
            );
            return;
        }
        state.toplevel_drag.drags.push(ToplevelDragRecord {
            resource: drag,
            source,
            attached: None,
        });
    }
}

impl Dispatch<xdg_toplevel_drag_v1::XdgToplevelDragV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &xdg_toplevel_drag_v1::XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        _data: &(),
        _handle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let id = resource.id();
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                let Some(surface_id) = toplevel
                    .data::<XdgToplevelData>()
                    .map(|data| compositor_surface_id(&data.surface))
                else {
                    return;
                };
                let toplevel_surfaces = &state.toplevel_surfaces;
                let Some(drag) = state
                    .toplevel_drag
                    .drags
                    .iter_mut()
                    .find(|drag| drag.resource.id() == id)
                else {
                    return;
                };
                if drag.attached.is_some_and(|attached| {
                    attached.surface_id != surface_id
                        && toplevel_surfaces.contains_key(&attached.surface_id)
                }) {
                    state.post_protocol_error_deferred(
                        client,
                        resource,
                        xdg_toplevel_drag_v1::Error::ToplevelAttached,
                        "a toplevel is already attached",
                    );
                    return;
                }
                drag.attached = Some(AttachedToplevel {
                    surface_id,
                    x_offset,
                    y_offset,
                });
                state.update_toplevel_drag_position();
            }
            xdg_toplevel_drag_v1::Request::Destroy => {
                let ongoing = state.active_drag_source_id().is_some_and(|source| {
                    state
                        .toplevel_drag
                        .drags
                        .iter()
                        .any(|drag| drag.resource.id() == id && drag.source == source)
                });
                if ongoing {
                    state.post_protocol_error_deferred(
                        client,
                        resource,
                        xdg_toplevel_drag_v1::Error::OngoingDrag,
                        "toplevel drag destroyed before the drag ended",
                    );
                }
                state.remove_toplevel_drag(&id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &xdg_toplevel_drag_v1::XdgToplevelDragV1,
        _data: &(),
    ) {
        state.remove_toplevel_drag(&resource.id());
    }
}
