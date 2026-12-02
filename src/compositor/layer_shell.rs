use super::*;
use crate::compositor::render::SurfaceTargetRect;
use crate::render_backend::buffer::SurfaceBufferSource;
use crate::window_lifecycle_animation::{LifecycleEffectKind, LifecycleSceneSample};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Layer {
    Background,
    Bottom,
    Top,
    Overlay,
    /// ext-session-lock surfaces. Not reachable from zwlr_layer_shell_v1;
    /// stacks above every other layer.
    SessionLock,
}

impl Layer {
    pub(super) const fn scene_rank(self) -> u8 {
        match self {
            Self::Background => 0,
            Self::Bottom => 1,
            Self::Top => 3,
            Self::Overlay => 4,
            Self::SessionLock => 5,
        }
    }

    pub(super) const fn doctor_name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Bottom => "bottom",
            Self::Top => "top",
            Self::Overlay => "overlay",
            Self::SessionLock => "session_lock",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyboardInteractivity {
    None,
    Exclusive,
    OnDemand,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LayerAnchors {
    pub(super) top: bool,
    pub(super) bottom: bool,
    pub(super) left: bool,
    pub(super) right: bool,
}

impl LayerAnchors {
    const fn contains_edge(self, edge: ExclusiveEdge) -> bool {
        match edge {
            ExclusiveEdge::Top => self.top,
            ExclusiveEdge::Bottom => self.bottom,
            ExclusiveEdge::Left => self.left,
            ExclusiveEdge::Right => self.right,
        }
    }

    const fn horizontal_opposite(self) -> bool {
        self.left && self.right
    }

    const fn vertical_opposite(self) -> bool {
        self.top && self.bottom
    }

    const fn exclusive_edge(self) -> Option<ExclusiveEdge> {
        match (
            self.top,
            self.bottom,
            self.left,
            self.right,
            self.horizontal_opposite(),
            self.vertical_opposite(),
        ) {
            (true, false, false, false, _, _) | (true, false, true, true, _, _) => {
                Some(ExclusiveEdge::Top)
            }
            (false, true, false, false, _, _) | (false, true, true, true, _, _) => {
                Some(ExclusiveEdge::Bottom)
            }
            (false, false, true, false, _, _) | (true, true, true, false, _, _) => {
                Some(ExclusiveEdge::Left)
            }
            (false, false, false, true, _, _) | (true, true, false, true, _, _) => {
                Some(ExclusiveEdge::Right)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExclusiveEdge {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LayerMargins {
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
    pub(super) left: i32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct LayerRequestedSize {
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LayerSurfaceCommitState {
    pub(super) layer: Layer,
    pub(super) anchors: LayerAnchors,
    pub(super) size: LayerRequestedSize,
    pub(super) margins: LayerMargins,
    pub(super) exclusive_zone: i32,
    /// Explicit exclusive edge (layer-shell v5 `set_exclusive_edge`). When
    /// unset the edge is deduced from the anchors.
    pub(super) exclusive_edge: Option<ExclusiveEdge>,
    pub(super) keyboard_interactivity: KeyboardInteractivity,
}

impl LayerSurfaceCommitState {
    fn exclusive_edge(self) -> Option<ExclusiveEdge> {
        if self.exclusive_zone <= 0 {
            return None;
        }
        match self.exclusive_edge {
            Some(edge) if self.anchors.contains_edge(edge) => Some(edge),
            _ => self.anchors.exclusive_edge(),
        }
    }

    fn reservation_extent(self, edge: ExclusiveEdge) -> u32 {
        let margin = match edge {
            ExclusiveEdge::Top => self.margins.top,
            ExclusiveEdge::Bottom => self.margins.bottom,
            ExclusiveEdge::Left => self.margins.left,
            ExclusiveEdge::Right => self.margins.right,
        };
        u32::try_from(self.exclusive_zone)
            .unwrap_or_default()
            .saturating_add(u32::try_from(margin.max(0)).unwrap_or_default())
    }
}

impl Default for LayerSurfaceCommitState {
    fn default() -> Self {
        Self {
            layer: Layer::Background,
            anchors: LayerAnchors::default(),
            size: LayerRequestedSize::default(),
            margins: LayerMargins::default(),
            exclusive_zone: 0,
            exclusive_edge: None,
            keyboard_interactivity: KeyboardInteractivity::None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LayerSurfaceCommitEffects {
    // These effects describe role policy only; content publication is not an effect here.
    layout_changed: bool,
    stack_changed: bool,
    focus_policy_changed: bool,
}

impl LayerSurfaceCommitEffects {
    fn between(previous: LayerSurfaceCommitState, next: LayerSurfaceCommitState) -> Self {
        let stack_changed = previous.layer != next.layer;
        Self {
            layout_changed: stack_changed
                || previous.anchors != next.anchors
                || previous.size != next.size
                || previous.margins != next.margins
                || previous.exclusive_zone != next.exclusive_zone
                || previous.exclusive_edge != next.exclusive_edge,
            stack_changed,
            focus_policy_changed: stack_changed
                || previous.keyboard_interactivity != next.keyboard_interactivity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LayerGeometry {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl LayerGeometry {
    const fn size(self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingLayerConfigure {
    pub(super) serial: u32,
    pub(super) geometry: LayerGeometry,
    pub(super) origin: LayerConfigureOrigin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CapturedLayerSurfaceCommitState {
    pub(super) state: LayerSurfaceCommitState,
    pub(super) acknowledged_configure: Option<PendingLayerConfigure>,
    pub(super) initial_configure_acknowledged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LayerConfigureOrigin {
    Initial,
    ClientSurfaceCommit { initiator_surface_id: u32 },
    CompositorLayout,
}

impl LayerConfigureOrigin {
    fn label(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::ClientSurfaceCommit { .. } => "client-commit",
            Self::CompositorLayout => "compositor-layout",
        }
    }

    fn debug_label(self) -> String {
        match self {
            Self::Initial => self.label().to_string(),
            Self::ClientSurfaceCommit {
                initiator_surface_id,
            } => format!("{}({initiator_surface_id})", self.label()),
            Self::CompositorLayout => self.label().to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerArrangeCause {
    ClientSurfaceCommit { surface_id: u32 },
    CompositorLayout,
}

impl LayerArrangeCause {
    fn configure_origin(self, target_surface_id: u32) -> LayerConfigureOrigin {
        match self {
            Self::ClientSurfaceCommit { surface_id } if surface_id == target_surface_id => {
                LayerConfigureOrigin::ClientSurfaceCommit {
                    initiator_surface_id: surface_id,
                }
            }
            Self::ClientSurfaceCommit { .. } | Self::CompositorLayout => {
                LayerConfigureOrigin::CompositorLayout
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayerLayoutRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl LayerLayoutRect {
    const fn from_output(output_size: OutputSize) -> Self {
        Self {
            x: 0,
            y: 0,
            width: output_size.width,
            height: output_size.height,
        }
    }

    fn reserve(&mut self, edge: ExclusiveEdge, amount: u32) {
        match edge {
            ExclusiveEdge::Top => {
                let applied = amount.min(self.height);
                self.y = self.y.saturating_add(applied as i32);
                self.height = self.height.saturating_sub(applied);
            }
            ExclusiveEdge::Bottom => {
                self.height = self.height.saturating_sub(amount.min(self.height));
            }
            ExclusiveEdge::Left => {
                let applied = amount.min(self.width);
                self.x = self.x.saturating_add(applied as i32);
                self.width = self.width.saturating_sub(applied);
            }
            ExclusiveEdge::Right => {
                self.width = self.width.saturating_sub(amount.min(self.width));
            }
        }
    }
}

/// Protocol object that owns a layer role: a wlr layer surface, or an
/// ext-session-lock surface laid out through the same layer machinery.
#[derive(Debug, Clone)]
pub(super) enum LayerRoleResource {
    Wlr(zwlr_layer_surface_v1::ZwlrLayerSurfaceV1),
    SessionLock(ext_session_lock_surface_v1::ExtSessionLockSurfaceV1),
}

/// Layer-role protocol violations, mapped onto the owning protocol's codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LayerRoleError {
    InvalidSize,
    InvalidExclusiveEdge,
    CommitBeforeConfigureAck,
}

impl LayerRoleResource {
    pub(super) fn id(&self) -> ObjectId {
        match self {
            Self::Wlr(resource) => resource.id(),
            Self::SessionLock(resource) => resource.id(),
        }
    }

    pub(super) fn client(&self) -> Option<Client> {
        match self {
            Self::Wlr(resource) => resource.client(),
            Self::SessionLock(resource) => resource.client(),
        }
    }

    pub(super) fn version(&self) -> u32 {
        match self {
            Self::Wlr(resource) => resource.version(),
            Self::SessionLock(resource) => resource.version(),
        }
    }

    pub(super) const fn is_session_lock(&self) -> bool {
        matches!(self, Self::SessionLock(_))
    }

    fn configure(&self, serial: u32, width: u32, height: u32) {
        match self {
            Self::Wlr(resource) => resource.configure(serial, width, height),
            Self::SessionLock(resource) => resource.configure(serial, width, height),
        }
    }
}

/// Retired configure serials remembered per layer surface for late acks.
const RETIRED_CONFIGURE_SERIAL_LIMIT: usize = 32;

#[derive(Debug, Clone)]
pub(super) struct LayerSurfaceRole {
    pub(super) surface: wl_surface::WlSurface,
    pub(super) resource: LayerRoleResource,
    /// Size of the most recently acknowledged configure.
    pub(super) acked_size: Option<(u32, u32)>,
    pub(super) client_pid: Option<u32>,
    pub(super) output_id: Option<u32>,
    /// Logical output the surface is laid out on: the one the client asked
    /// for, or the focused output when it left the choice to the compositor.
    pub(super) output: Option<OutputId>,
    pub(super) namespace: String,
    pub(super) pending: LayerSurfaceCommitState,
    pub(super) committed: LayerSurfaceCommitState,
    pub(super) initial_configure_sent: bool,
    pub(super) initial_configure_acknowledged: bool,
    pub(super) pending_configures: VecDeque<PendingLayerConfigure>,
    pub(super) pending_ack_for_next_surface_commit: Option<PendingLayerConfigure>,
    pub(super) last_acknowledged_serial: Option<u32>,
    /// Serials sent to this role that an unmap retired before the client acked them. The
    /// client may still ack one of those: the configure was in flight when it unmapped. That
    /// late ack is harmless and is ignored instead of killing the client.
    pub(super) retired_configure_serials: Vec<u32>,
    pub(super) last_configure_size: Option<(u32, u32)>,
    pub(super) mapped: bool,
    pub(super) geometry: Option<LayerGeometry>,
    pub(super) version: u32,
    // Stable within a mapped lifecycle; content and mapped role-state commits do not refresh it.
    pub(super) order: u64,
}

impl LayerSurfaceRole {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        surface: wl_surface::WlSurface,
        resource: LayerRoleResource,
        client_pid: Option<u32>,
        output_id: Option<u32>,
        namespace: String,
        layer: Layer,
        version: u32,
        order: u64,
    ) -> Self {
        let state = LayerSurfaceCommitState {
            layer,
            ..LayerSurfaceCommitState::default()
        };
        Self {
            surface,
            resource,
            acked_size: None,
            client_pid,
            output_id,
            output: None,
            namespace,
            pending: state,
            committed: state,
            initial_configure_sent: false,
            initial_configure_acknowledged: false,
            pending_configures: VecDeque::new(),
            pending_ack_for_next_surface_commit: None,
            last_acknowledged_serial: None,
            retired_configure_serials: Vec::new(),
            last_configure_size: None,
            mapped: false,
            geometry: None,
            version,
            order,
        }
    }
}

fn layer_surface_debug_details(
    surface_id: u32,
    role: &LayerSurfaceRole,
    pending_surface_size: Option<BufferSize>,
) -> String {
    let pending_serials = role
        .pending_configures
        .iter()
        .take(8)
        .map(|configure| format!("{}:{}", configure.serial, configure.origin.debug_label()))
        .collect::<Vec<_>>()
        .join(",");
    let pending_serials = if role.pending_configures.len() > 8 {
        format!("[{pending_serials},...]")
    } else {
        format!("[{pending_serials}]")
    };
    let pending_ack = role
        .pending_ack_for_next_surface_commit
        .as_ref()
        .map_or_else(
            || "none".to_string(),
            |configure| configure.serial.to_string(),
        );
    let last_ack = role
        .last_acknowledged_serial
        .map_or_else(|| "none".to_string(), |serial| serial.to_string());
    let requested_size = format!("{}x{}", role.pending.size.width, role.pending.size.height);
    let buffer_size = pending_surface_size.map_or_else(
        || "none".to_string(),
        |size| format!("{}x{}", size.width, size.height),
    );
    let geometry = role.geometry.map_or_else(
        || "none".to_string(),
        |geometry| {
            format!(
                "{},{} {}x{}",
                geometry.x, geometry.y, geometry.width, geometry.height
            )
        },
    );
    let configure_serial = role.pending_configures.back().map_or_else(
        || "none".to_string(),
        |configure| configure.serial.to_string(),
    );
    let configure_origin = role.pending_configures.back().map_or_else(
        || "none".to_string(),
        |configure| configure.origin.debug_label(),
    );
    format!(
        "pid={} surface={} wl_surface={} layer_surface={} namespace={} layer={:?} mapped={} initial_configure_sent={} initial_configure_acknowledged={} configure_serial={} configure_origin={} pending={} pending_ack={} last_ack={} requested={} buffer={} geometry={} output={:?} version={}",
        role.client_pid
            .map_or_else(|| "none".to_string(), |pid| pid.to_string()),
        surface_id,
        role.surface.id().protocol_id(),
        role.resource.id().protocol_id(),
        role.namespace,
        role.committed.layer,
        role.mapped,
        role.initial_configure_sent,
        role.initial_configure_acknowledged,
        configure_serial,
        configure_origin,
        pending_serials,
        pending_ack,
        last_ack,
        requested_size,
        buffer_size,
        geometry,
        role.output_id,
        role.version,
    )
}

impl CompositorState {
    pub(in crate::compositor) fn register_layer_surface(
        &mut self,
        surface: wl_surface::WlSurface,
        resource: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        client_pid: Option<u32>,
        output: Option<wl_output::WlOutput>,
        namespace: String,
        layer: Layer,
    ) {
        let surface_id = compositor_surface_id(&surface);
        self.layer_surface_order = self.layer_surface_order.saturating_add(1);
        let output_id = output.as_ref().map(Resource::id).map(|id| id.protocol_id());
        let layout_output = output
            .as_ref()
            .and_then(|output| {
                self.output_resources
                    .iter()
                    .find(|binding| binding.resource.id() == output.id())
                    .map(|binding| binding.output_id)
            })
            .or_else(|| self.workspace_manager.focused_output());
        let version = resource.version();
        let mut role = LayerSurfaceRole::new(
            surface,
            LayerRoleResource::Wlr(resource),
            client_pid,
            output_id,
            namespace,
            layer,
            version,
            self.layer_surface_order,
        );
        role.output = layout_output;
        self.layer_surfaces.insert(surface_id, role);
        self.store_surface_placement(surface_id, SurfacePlacement::root());
        self.sync_scene_surface_metadata(surface_id);
        layer_shell_debug_log(|| {
            let role = self.layer_surfaces.get(&surface_id);
            format!(
                "create surface={surface_id} output={layout_output:?} wl_output={output_id:?} namespace={}",
                role.map_or("", |role| role.namespace.as_str()),
            )
        });
    }

    fn post_layer_role_error(
        &mut self,
        surface_id: u32,
        resource: &LayerRoleResource,
        error: LayerRoleError,
        message: String,
    ) {
        let Some(client) = resource.client() else {
            self.note_protocol_error_metric();
            return;
        };
        match resource {
            LayerRoleResource::Wlr(resource) => {
                let code = match error {
                    LayerRoleError::InvalidSize => zwlr_layer_surface_v1::Error::InvalidSize,
                    LayerRoleError::InvalidExclusiveEdge => {
                        zwlr_layer_surface_v1::Error::InvalidExclusiveEdge
                    }
                    LayerRoleError::CommitBeforeConfigureAck => {
                        zwlr_layer_surface_v1::Error::InvalidSurfaceState
                    }
                };
                self.post_protocol_error_deferred_with_details(
                    &client,
                    resource,
                    code,
                    message,
                    Some(surface_id),
                    ProtocolErrorCategory::InvalidState,
                );
            }
            LayerRoleResource::SessionLock(resource) => {
                // Lock surfaces carry a compositor-owned layout, so only the
                // configure-ordering violation is reachable from a client.
                self.post_protocol_error_deferred_with_details(
                    &client,
                    resource,
                    ext_session_lock_surface_v1::Error::CommitBeforeFirstAck,
                    message,
                    Some(surface_id),
                    ProtocolErrorCategory::InvalidState,
                );
            }
        }
    }

    /// Registers an ext-session-lock surface as a full-output layer role on
    /// the session-lock layer and sends its first configure immediately.
    pub(in crate::compositor) fn register_session_lock_layer_surface(
        &mut self,
        surface: wl_surface::WlSurface,
        resource: LayerRoleResource,
        client_pid: Option<u32>,
        wl_output_id: Option<u32>,
        output: Option<OutputId>,
    ) {
        let surface_id = compositor_surface_id(&surface);
        self.layer_surface_order = self.layer_surface_order.saturating_add(1);
        let version = resource.version();
        let mut role = LayerSurfaceRole::new(
            surface,
            resource,
            client_pid,
            wl_output_id,
            "session-lock".to_string(),
            Layer::SessionLock,
            version,
            self.layer_surface_order,
        );
        let state = LayerSurfaceCommitState::session_lock();
        role.pending = state;
        role.committed = state;
        role.output = output.or_else(|| self.workspace_manager.focused_output());
        self.layer_surfaces.insert(surface_id, role);
        self.store_surface_placement(surface_id, SurfacePlacement::root());
        self.sync_scene_surface_metadata(surface_id);
        self.configure_layer_surface(surface_id);
    }

    pub(in crate::compositor) fn capture_layer_surface_commit_state(
        &mut self,
        surface_id: u32,
    ) -> Result<Option<CapturedLayerSurfaceCommitState>, ()> {
        let Some(role) = self.layer_surfaces.get(&surface_id) else {
            return Ok(None);
        };
        if let Some(edge) = role.pending.exclusive_edge
            && !role.pending.anchors.contains_edge(edge)
        {
            let resource = role.resource.clone();
            self.post_layer_role_error(
                surface_id,
                &resource,
                LayerRoleError::InvalidExclusiveEdge,
                "exclusive edge is not one of the surface anchors".to_string(),
            );
            return Err(());
        }
        if let Err(message) = validate_layer_surface_size(role.pending) {
            let resource = role.resource.clone();
            self.post_layer_role_error(surface_id, &resource, LayerRoleError::InvalidSize, message);
            return Err(());
        }
        let role = self
            .layer_surfaces
            .get_mut(&surface_id)
            .expect("layer surface disappeared during commit capture");
        Ok(Some(CapturedLayerSurfaceCommitState {
            state: role.pending,
            acknowledged_configure: role.pending_ack_for_next_surface_commit.take(),
            initial_configure_acknowledged: role.initial_configure_acknowledged,
        }))
    }

    pub(in crate::compositor) fn apply_layer_surface_commit(
        &mut self,
        surface_id: u32,
        captured: CapturedLayerSurfaceCommitState,
    ) -> bool {
        if !self.layer_surfaces.contains_key(&surface_id) {
            return true;
        }
        let previous_usable = self.reserved_usable_geometries();
        let effects = match self.apply_captured_layer_surface_state(surface_id, captured) {
            Some(effects) => effects,
            None => {
                return false;
            }
        };
        if self
            .layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| role.mapped)
        {
            self.apply_layer_surface_commit_effects(
                effects,
                previous_usable,
                LayerArrangeCause::ClientSurfaceCommit { surface_id },
            );
        }
        if self
            .layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| !role.initial_configure_sent)
        {
            self.configure_layer_surface(surface_id);
        }
        true
    }

    pub(in crate::compositor) fn layer_surface_can_publish_buffer(
        &mut self,
        surface_id: u32,
        pending_surface_size: Option<BufferSize>,
        captured: CapturedLayerSurfaceCommitState,
    ) -> bool {
        if !self.layer_surfaces.contains_key(&surface_id) {
            return true;
        }
        let previous_usable = self.reserved_usable_geometries();
        let Some(effects) = self.apply_captured_layer_surface_state(surface_id, captured) else {
            return false;
        };
        if self
            .layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| role.mapped)
        {
            self.apply_layer_surface_commit_effects(
                effects,
                previous_usable,
                LayerArrangeCause::ClientSurfaceCommit { surface_id },
            );
        }
        let Some(role) = self.layer_surfaces.get(&surface_id) else {
            return false;
        };
        let requires_initial_ack = !role.mapped && !captured.initial_configure_acknowledged;
        if !role.initial_configure_sent || requires_initial_ack {
            let resource = role.resource.clone();
            let debug_details = layer_surface_debug_details(surface_id, role, pending_surface_size);
            self.post_layer_role_error(
                surface_id,
                &resource,
                LayerRoleError::CommitBeforeConfigureAck,
                "layer surface buffer committed before configure was acknowledged".to_string(),
            );
            layer_shell_debug_log(|| {
                format!("commit {debug_details} rejected=buffer-before-configure-ack")
            });
            return false;
        }
        true
    }

    pub(in crate::compositor) fn note_layer_surface_mapped(&mut self, surface_id: u32) {
        let Some(role) = self.layer_surfaces.get(&surface_id) else {
            return;
        };
        if role.mapped {
            return;
        }
        let previous_usable = self.reserved_usable_geometries();
        self.layer_surface_order = self.layer_surface_order.saturating_add(1);
        let activation_order = self.layer_surface_order;
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.mapped = true;
            role.order = activation_order;
            if role.namespace == "astrea-paper-wallpaper" {
                self.paper_wallpaper_cache.set(None);
            }
        }
        self.arrange_layer_surfaces_and_reconfigure_stateful_windows_from(
            previous_usable,
            LayerArrangeCause::CompositorLayout,
        );
        if self.layer_surfaces.get(&surface_id).is_some_and(|role| {
            role.committed.keyboard_interactivity == KeyboardInteractivity::Exclusive
        }) {
            self.recompute_layer_keyboard_focus();
        }
        self.reorder_layer_surfaces_by_committed_stack();
        self.reconcile_idle_inhibition();
        self.sync_desktop_reveal_for_edit_mode();
        layer_shell_debug_log(|| {
            let role = self.layer_surfaces.get(&surface_id);
            format!(
                "map surface={surface_id} output={:?} namespace={}",
                role.and_then(|role| role.output),
                role.map_or("", |role| role.namespace.as_str()),
            )
        });
    }

    pub(in crate::compositor) fn note_layer_surface_unmapped(&mut self, surface_id: u32) {
        let previous_usable = self.reserved_usable_geometries();
        let Some(role) = self.layer_surfaces.get_mut(&surface_id) else {
            return;
        };
        let was_mapped = role.mapped;
        role.mapped = false;
        if role.namespace == "astrea-paper-wallpaper" {
            self.paper_wallpaper_cache.set(None);
        }
        role.initial_configure_acknowledged = false;
        role.pending_ack_for_next_surface_commit = None;
        role.last_acknowledged_serial = None;
        // Keep earlier retirements: the client can unmap, remap (which sends a new
        // configure) and only then ack the configure it had in flight.
        let retired: Vec<u32> = role
            .pending_configures
            .drain(..)
            .map(|configure| configure.serial)
            .collect();
        role.retired_configure_serials.extend(retired);
        let excess = role
            .retired_configure_serials
            .len()
            .saturating_sub(RETIRED_CONFIGURE_SERIAL_LIMIT);
        role.retired_configure_serials.drain(..excess);
        role.last_configure_size = None;
        role.initial_configure_sent = false;
        // The unmap returns the surface to its initial state. Send the fresh configure now
        // instead of waiting for another empty commit: xwayland-satellite waits for a
        // configure after its null commit and never sends one.
        self.configure_layer_surface(surface_id);
        if was_mapped {
            self.unregister_layer_surface_popups(surface_id);
            self.arrange_layer_surfaces_and_reconfigure_stateful_windows_from(
                previous_usable,
                LayerArrangeCause::CompositorLayout,
            );
            self.reorder_layer_surfaces_by_committed_stack();
        }
        self.recompute_layer_keyboard_focus();
        self.reconcile_idle_inhibition();
        self.sync_desktop_reveal_for_edit_mode();
        layer_shell_debug_log(|| format!("unmap surface={surface_id}"));
    }

    pub(in crate::compositor) fn associate_layer_surface_popup(
        &mut self,
        surface_id: u32,
        popup_surface_id: u32,
    ) -> Result<(), &'static str> {
        if !self
            .layer_surfaces
            .get(&surface_id)
            .is_some_and(|role| role.mapped && role.initial_configure_sent)
        {
            return Err("layer parent is not mapped");
        }
        let Some(popup_role) = self.popup_surfaces.get_mut(&popup_surface_id) else {
            return Err("popup is not registered");
        };
        if popup_role.parent_surface_id.is_some() {
            return Err("popup already has a parent");
        }
        popup_role.parent_surface_id = Some(surface_id);
        self.relink_popup_node(
            popup_surface_id,
            PopupOwner::LayerSurface(surface_id),
            surface_id,
        );
        self.set_surface_placement(
            popup_surface_id,
            SurfacePlacement::subsurface(surface_id, 0, 0),
        );
        self.reorder_layer_surfaces_by_committed_stack();
        Ok(())
    }

    fn unregister_layer_surface_popups(&mut self, surface_id: u32) {
        self.dismiss_popup_children_for_parent(surface_id);
    }

    pub(in crate::compositor) fn destroy_layer_surface_role(&mut self, surface_id: u32) {
        self.teardown_layer_surface(surface_id);
        layer_shell_debug_log(|| format!("destroy surface={surface_id}"));
    }

    pub(in crate::compositor) fn teardown_layer_surface(&mut self, surface_id: u32) {
        if !self.layer_surfaces.contains_key(&surface_id) {
            return;
        }
        let previous_usable = self.reserved_usable_geometries();
        self.unregister_layer_surface_popups(surface_id);
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.mapped = false;
            role.initial_configure_acknowledged = false;
            role.pending_ack_for_next_surface_commit = None;
            role.last_acknowledged_serial = None;
            role.pending_configures.clear();
            role.last_configure_size = None;
            role.initial_configure_sent = false;
        }
        if self
            .layer_surfaces
            .remove(&surface_id)
            .is_some_and(|role| role.namespace == "astrea-paper-wallpaper")
        {
            self.paper_wallpaper_cache.set(None);
        }
        self.deactivate_role_instance_if(surface_id, SurfaceRole::LayerSurface);
        self.unmap_surface_content(surface_id);
        self.arrange_layer_surfaces_and_reconfigure_stateful_windows_from(
            previous_usable,
            LayerArrangeCause::CompositorLayout,
        );
        self.reorder_layer_surfaces_by_committed_stack();
        self.recompute_layer_keyboard_focus();
        self.sync_desktop_reveal_for_edit_mode();
    }

    pub(in crate::compositor) fn ack_layer_surface_configure(
        &mut self,
        surface_id: u32,
        serial: u32,
    ) -> bool {
        let Some(role) = self.layer_surfaces.get_mut(&surface_id) else {
            return false;
        };
        let Some(position) = role
            .pending_configures
            .iter()
            .position(|configure| configure.serial == serial)
        else {
            if role.retired_configure_serials.contains(&serial) {
                // A client that took the configure it had in flight for the remap one has
                // handled a configure: let its next buffer map instead of killing it. The
                // configure sent on unmap stays pending and ackable.
                if !role.mapped && role.initial_configure_sent {
                    role.initial_configure_acknowledged = true;
                }
                layer_shell_debug_log(|| {
                    format!("ack surface={surface_id} serial={serial} retired by unmap, ignored")
                });
                return true;
            }
            layer_shell_debug_log(|| format!("ack surface={surface_id} serial={serial} unknown"));
            return false;
        };
        let configure = {
            let mut acknowledged = role.pending_configures.drain(..=position);
            let Some(configure) = acknowledged.next_back() else {
                return false;
            };
            configure
        };
        if !role.mapped {
            role.initial_configure_acknowledged = true;
        }
        role.last_acknowledged_serial = Some(serial);
        role.acked_size = Some(configure.geometry.size());
        role.pending_ack_for_next_surface_commit = Some(configure);
        let debug_details = layer_surface_debug_details(surface_id, role, None);
        layer_shell_debug_log(|| format!("ack {debug_details}"));
        true
    }

    pub(in crate::compositor) fn set_layer_surface_pending_layer(
        &mut self,
        surface_id: u32,
        layer: Layer,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.layer = layer;
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_size(
        &mut self,
        surface_id: u32,
        width: u32,
        height: u32,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.size = LayerRequestedSize { width, height };
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_anchor(
        &mut self,
        surface_id: u32,
        anchors: LayerAnchors,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.anchors = anchors;
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_margins(
        &mut self,
        surface_id: u32,
        margins: LayerMargins,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.margins = margins;
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_exclusive_zone(
        &mut self,
        surface_id: u32,
        exclusive_zone: i32,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.exclusive_zone = exclusive_zone;
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_exclusive_edge(
        &mut self,
        surface_id: u32,
        edge: Option<ExclusiveEdge>,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.exclusive_edge = edge;
        }
    }

    pub(in crate::compositor) fn set_layer_surface_pending_keyboard_interactivity(
        &mut self,
        surface_id: u32,
        keyboard_interactivity: KeyboardInteractivity,
    ) {
        if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
            role.pending.keyboard_interactivity = keyboard_interactivity;
        }
    }

    fn apply_captured_layer_surface_state(
        &mut self,
        surface_id: u32,
        captured: CapturedLayerSurfaceCommitState,
    ) -> Option<LayerSurfaceCommitEffects> {
        let Some(previous) = self
            .layer_surfaces
            .get(&surface_id)
            .map(|role| role.committed)
        else {
            return Some(LayerSurfaceCommitEffects::default());
        };
        if let Err(message) = validate_layer_surface_size(captured.state) {
            let resource = self.layer_surfaces[&surface_id].resource.clone();
            self.post_layer_role_error(surface_id, &resource, LayerRoleError::InvalidSize, message);
            return None;
        }
        let effects = LayerSurfaceCommitEffects::between(previous, captured.state);
        let Some(role) = self.layer_surfaces.get_mut(&surface_id) else {
            return Some(LayerSurfaceCommitEffects::default());
        };
        if role.namespace == "astrea-paper-wallpaper"
            && role.committed.layer != captured.state.layer
        {
            self.paper_wallpaper_cache.set(None);
        }
        role.committed = captured.state;
        self.sync_scene_surface_metadata(surface_id);
        Some(effects)
    }

    fn apply_layer_surface_commit_effects(
        &mut self,
        effects: LayerSurfaceCommitEffects,
        previous_usable: Vec<(OutputId, LayerLayoutRect)>,
        cause: LayerArrangeCause,
    ) {
        if effects.layout_changed {
            self.arrange_layer_surfaces_and_reconfigure_stateful_windows_from(
                previous_usable,
                cause,
            );
        }
        if effects.stack_changed {
            self.reorder_layer_surfaces_by_committed_stack();
        }
        if effects.focus_policy_changed {
            self.recompute_layer_keyboard_focus();
            self.sync_desktop_reveal_for_edit_mode();
        }
    }

    fn configure_layer_surface(&mut self, surface_id: u32) {
        let Some(geometry) = self.arranged_layer_geometry_for_surface(surface_id) else {
            return;
        };
        self.send_layer_surface_configure(surface_id, geometry, LayerConfigureOrigin::Initial);
    }

    fn send_layer_surface_configure(
        &mut self,
        surface_id: u32,
        geometry: LayerGeometry,
        origin: LayerConfigureOrigin,
    ) {
        let serial = self.next_configure_serial();
        let Some(role) = self.layer_surfaces.get_mut(&surface_id) else {
            return;
        };
        let configure = PendingLayerConfigure {
            serial,
            geometry,
            origin,
        };
        role.initial_configure_sent = true;
        role.geometry = Some(geometry);
        role.last_configure_size = Some(geometry.size());
        role.pending_configures.push_back(configure);
        role.resource
            .configure(serial, geometry.width, geometry.height);
        layer_shell_debug_log(|| {
            format!(
                "configure {} serial={serial} size={}x{} origin={}",
                layer_surface_debug_details(surface_id, role, None),
                geometry.width,
                geometry.height,
                origin.label()
            )
        });
    }

    pub(in crate::compositor) fn reconfigure_layer_surfaces_for_output_change(&mut self) {
        self.arrange_layer_surfaces(LayerArrangeCause::CompositorLayout);
    }

    pub(in crate::compositor) fn usable_output_geometry(&self) -> OutputRect {
        let usable = self.reserved_usable_geometry();
        OutputRect {
            x: f64::from(usable.x),
            y: f64::from(usable.y),
            width: f64::from(usable.width),
            height: f64::from(usable.height),
        }
    }

    pub(in crate::compositor) fn direct_scanout_layer_shell_doctor_detail(
        &self,
        root_surface_id: u32,
    ) -> Option<String> {
        const MAX_SURFACE_DETAILS: usize = 32;
        let role = self.layer_surfaces.get(&root_surface_id)?;
        let surfaces = self.active_scene_surfaces();
        let origins = self.active_scene_surface_origins();
        let targets = render::surface_render_space_targets(surfaces, origins, 1.0);
        let output = SurfaceTargetRect::new(0, 0, self.output_size.width, self.output_size.height);
        let root_surfaces = surfaces
            .iter()
            .enumerate()
            .filter(|(_, surface)| {
                self.root_surface_id_for_surface(surface.surface_id) == root_surface_id
            })
            .collect::<Vec<_>>();
        let surface_details = root_surfaces
            .iter()
            .take(MAX_SURFACE_DETAILS)
            .map(|(index, surface)| {
                let target = targets.get(*index).copied();
                let format = surface
                    .dmabuf_handle()
                    .map(|buffer| format!("0x{:08x}", buffer.format().as_fourcc()))
                    .unwrap_or_else(|| "unknown".to_string());
                format!(
                    "{{id:{} buffer_source:{} format:{} target:{} intersects_output:{}}}",
                    surface.surface_id,
                    match surface.buffer_source() {
                        SurfaceBufferSource::Shm => "shm",
                        SurfaceBufferSource::Dmabuf => "dmabuf",
                    },
                    format,
                    target.map_or_else(
                        || "unknown".to_string(),
                        |target| {
                            format!(
                                "{},{},{},{}",
                                target.x(),
                                target.y(),
                                target.width(),
                                target.height()
                            )
                        },
                    ),
                    target.is_some_and(|target| target.intersects(output)),
                )
            })
            .collect::<Vec<_>>();
        let geometry = role.geometry.map_or_else(
            || "none".to_string(),
            |geometry| {
                format!(
                    "{},{},{},{}",
                    geometry.x, geometry.y, geometry.width, geometry.height
                )
            },
        );
        let geometry_intersects_output = role.geometry.is_some_and(|geometry| {
            i64::from(geometry.x) < i64::from(self.output_size.width)
                && i64::from(geometry.y) < i64::from(self.output_size.height)
                && i64::from(geometry.x) + i64::from(geometry.width) > 0
                && i64::from(geometry.y) + i64::from(geometry.height) > 0
        });
        Some(format!(
            "{{root:{} kind:layer_shell namespace:{} layer:{} mapped:{} geometry:{} surface_count:{} intersects_output:{} surfaces:[{}] surfaces_truncated:{}}}",
            root_surface_id,
            role.namespace,
            role.committed.layer.doctor_name(),
            role.mapped,
            geometry,
            root_surfaces.len(),
            geometry_intersects_output,
            surface_details.join(","),
            root_surfaces.len() > MAX_SURFACE_DETAILS,
        ))
    }

    /// Live outputs in layout order. Empty only after the native output was
    /// withdrawn, in which case layout falls back to the native output size.
    fn layout_output_ids(&self) -> Vec<OutputId> {
        self.logical_outputs
            .keys()
            .copied()
            .filter(|output_id| self.logical_output_ids.contains(output_id))
            .collect()
    }

    /// Full layout rectangle of an output. The native output keeps its
    /// historical origin-anchored mode size until layout becomes per head.
    fn output_layout_rect(&self, output_id: Option<OutputId>) -> LayerLayoutRect {
        let native = LayerLayoutRect::from_output(self.output_size);
        let Some(output_id) = output_id else {
            return native;
        };
        if Some(output_id) == self.native_output_id() {
            return native;
        }
        let Some(output) = self.logical_outputs.get(&output_id) else {
            return native;
        };
        let (width, height) = output.logical_size();
        LayerLayoutRect {
            x: output.position.0,
            y: output.position.1,
            width: width.max(1) as u32,
            height: height.max(1) as u32,
        }
    }

    /// Output a layer surface is laid out on; surfaces whose output is gone
    /// fall back to the native output.
    pub(in crate::compositor) fn layer_role_output(
        &self,
        role: &LayerSurfaceRole,
    ) -> Option<OutputId> {
        role.output
            .filter(|output_id| self.logical_output_ids.contains(output_id))
            .or_else(|| {
                self.native_output_id()
                    .filter(|output_id| self.logical_output_ids.contains(output_id))
            })
    }

    /// Full layout rectangle of the output that contains the global point,
    /// or of the native output when no output does. Popups are constrained
    /// to this area, like KWin and wlroots do.
    pub(in crate::compositor) fn output_layout_rect_containing(
        &self,
        x: i32,
        y: i32,
    ) -> (i32, i32, i32, i32) {
        let rect_tuple = |rect: LayerLayoutRect| {
            (
                rect.x,
                rect.y,
                i32::try_from(rect.width).unwrap_or(i32::MAX),
                i32::try_from(rect.height).unwrap_or(i32::MAX),
            )
        };
        self.layout_output_ids()
            .into_iter()
            .map(|output_id| rect_tuple(self.output_layout_rect(Some(output_id))))
            .find(|&(out_x, out_y, width, height)| {
                x >= out_x
                    && y >= out_y
                    && x < out_x.saturating_add(width)
                    && y < out_y.saturating_add(height)
            })
            .unwrap_or_else(|| rect_tuple(self.output_layout_rect(self.native_output_id())))
    }

    /// Output that lays out windows of `location`: a regular workspace's
    /// owner, or the focused output for special workspaces.
    pub(in crate::compositor) fn output_for_location(
        &self,
        location: WorkspaceLocation,
    ) -> Option<OutputId> {
        let owner = match location {
            WorkspaceLocation::Regular(workspace) => {
                self.workspace_manager.workspace_output(workspace)
            }
            WorkspaceLocation::Special(_) => self.workspace_manager.focused_output(),
        };
        owner
            .or_else(|| self.workspace_manager.focused_output())
            .or_else(|| self.native_output_id())
            .filter(|output_id| self.logical_output_ids.contains(output_id))
    }

    fn reserved_usable_geometry_for(&self, output_id: Option<OutputId>) -> LayerLayoutRect {
        let mut usable = self.output_layout_rect(output_id);
        let mut roles = self
            .layer_surfaces
            .values()
            .filter(|role| self.layer_role_output(role) == output_id)
            .collect::<Vec<_>>();
        roles.sort_by_key(|role| (role.committed.layer, role.order));
        for role in roles {
            if !role.mapped || role.committed.exclusive_zone <= 0 {
                continue;
            }
            if let Some(edge) = role.committed.exclusive_edge() {
                usable.reserve(edge, role.committed.reservation_extent(edge));
            }
        }
        usable
    }

    /// Usable geometry of the focused output.
    fn reserved_usable_geometry(&self) -> LayerLayoutRect {
        let output_id = self
            .workspace_manager
            .focused_output()
            .filter(|output_id| self.logical_output_ids.contains(output_id))
            .or_else(|| self.layout_output_ids().first().copied());
        self.reserved_usable_geometry_for(output_id)
    }

    fn reserved_usable_geometries(&self) -> Vec<(OutputId, LayerLayoutRect)> {
        self.layout_output_ids()
            .into_iter()
            .map(|output_id| {
                (
                    output_id,
                    self.reserved_usable_geometry_for(Some(output_id)),
                )
            })
            .collect()
    }

    /// Full logical rectangle of the output that shows `location`.
    pub(in crate::compositor) fn output_geometry_for_location(
        &self,
        location: WorkspaceLocation,
    ) -> OutputRect {
        let full = self.output_layout_rect(self.output_for_location(location));
        OutputRect {
            x: f64::from(full.x),
            y: f64::from(full.y),
            width: f64::from(full.width),
            height: f64::from(full.height),
        }
    }

    pub(in crate::compositor) fn usable_output_geometry_for_location(
        &self,
        location: WorkspaceLocation,
    ) -> OutputRect {
        let usable = self.reserved_usable_geometry_for(self.output_for_location(location));
        OutputRect {
            x: f64::from(usable.x),
            y: f64::from(usable.y),
            width: f64::from(usable.width),
            height: f64::from(usable.height),
        }
    }

    fn arranged_layer_geometry_for_surface(&self, target_surface_id: u32) -> Option<LayerGeometry> {
        self.arranged_layer_geometries(Some(target_surface_id))
            .remove(&target_surface_id)
    }

    fn arranged_layer_geometries(
        &self,
        include_unmapped_surface_id: Option<u32>,
    ) -> HashMap<u32, LayerGeometry> {
        let outputs = self.layout_output_ids();
        if outputs.is_empty() {
            return self.arranged_layer_geometries_on(None, include_unmapped_surface_id);
        }
        let mut geometries = HashMap::default();
        for output_id in outputs {
            geometries.extend(
                self.arranged_layer_geometries_on(Some(output_id), include_unmapped_surface_id),
            );
        }
        geometries
    }

    fn arranged_layer_geometries_on(
        &self,
        output_id: Option<OutputId>,
        include_unmapped_surface_id: Option<u32>,
    ) -> HashMap<u32, LayerGeometry> {
        let full = self.output_layout_rect(output_id);
        let mut usable = full;
        let on_output = |role: &LayerSurfaceRole| self.layer_role_output(role) == output_id;
        let is_active = |surface_id: u32, role: &LayerSurfaceRole| {
            role.mapped
                || role.initial_configure_sent
                || include_unmapped_surface_id == Some(surface_id)
        };

        let mut exclusive = self
            .layer_surfaces
            .iter()
            .filter_map(|(surface_id, role)| {
                if !role.mapped || !on_output(role) {
                    return None;
                }
                role.committed
                    .exclusive_edge()
                    .map(|edge| (*surface_id, role.committed, edge, role.order))
            })
            .collect::<Vec<_>>();
        exclusive.sort_by_key(|(_, state, _, order)| (state.layer, *order));

        let mut geometries = HashMap::default();
        for (surface_id, state, edge, _) in exclusive {
            let geometry = self.calculate_layer_geometry_in_rect(state, usable);
            geometries.insert(surface_id, geometry);
            usable.reserve(edge, state.reservation_extent(edge));
        }

        let mut remaining = self
            .layer_surfaces
            .iter()
            .filter_map(|(surface_id, role)| {
                (on_output(role)
                    && is_active(*surface_id, role)
                    && !geometries.contains_key(surface_id))
                .then_some((*surface_id, role.committed, role.order))
            })
            .collect::<Vec<_>>();
        remaining.sort_by_key(|(_, state, order)| (state.layer, *order));
        for (surface_id, state, _) in remaining {
            let rect = if state.exclusive_zone == -1 {
                full
            } else {
                usable
            };
            geometries.insert(
                surface_id,
                self.calculate_layer_geometry_in_rect(state, rect),
            );
        }

        geometries
    }

    fn arrange_layer_surfaces(&mut self, cause: LayerArrangeCause) {
        self.compliance_metrics
            .note_layer_surface_arrangement_pass();
        let mut geometries = self
            .arranged_layer_geometries(None)
            .into_iter()
            .collect::<Vec<_>>();
        geometries.sort_by_key(|(surface_id, _)| *surface_id);
        for (surface_id, geometry) in geometries {
            if let Some(role) = self.layer_surfaces.get_mut(&surface_id) {
                role.geometry = Some(geometry);
            }
            self.set_surface_placement(
                surface_id,
                SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
            );
            // Output membership follows the arranged position, not the
            // origin the surface held before its first arrangement.
            self.reconcile_surface_tree_output_memberships(surface_id);
            if self.layer_surface_needs_size_configure(surface_id, geometry) {
                self.send_layer_surface_configure(
                    surface_id,
                    geometry,
                    cause.configure_origin(surface_id),
                );
            }
            layer_shell_debug_log(|| {
                format!(
                    "arrange surface={surface_id} geometry={},{} {}x{}",
                    geometry.x, geometry.y, geometry.width, geometry.height
                )
            });
        }
        let usable = self.reserved_usable_geometry();
        layer_shell_debug_log(|| {
            format!(
                "usable geometry={},{} {}x{}",
                usable.x, usable.y, usable.width, usable.height
            )
        });
    }

    fn arrange_layer_surfaces_and_reconfigure_stateful_windows_from(
        &mut self,
        previous_usable: Vec<(OutputId, LayerLayoutRect)>,
        cause: LayerArrangeCause,
    ) {
        self.arrange_layer_surfaces(cause);
        if self.reserved_usable_geometries() != previous_usable {
            let _ = self.reflow_usable_output_geometry();
        }
    }

    fn layer_surface_needs_size_configure(&self, surface_id: u32, geometry: LayerGeometry) -> bool {
        let Some(role) = self.layer_surfaces.get(&surface_id) else {
            return false;
        };
        if !role.mapped && !role.initial_configure_sent {
            return false;
        }
        role.pending_configures
            .back()
            .map(|configure| configure.geometry.size())
            .or(role.last_configure_size)
            .is_some_and(|size| size != geometry.size())
    }

    fn calculate_layer_geometry_in_rect(
        &self,
        state: LayerSurfaceCommitState,
        rect: LayerLayoutRect,
    ) -> LayerGeometry {
        let output_width = i64::from(rect.width);
        let output_height = i64::from(rect.height);
        let margins = state.margins;
        let horizontal_margins = i64::from(margins.left).saturating_add(i64::from(margins.right));
        let vertical_margins = i64::from(margins.top).saturating_add(i64::from(margins.bottom));
        let available_width = output_width.saturating_sub(horizontal_margins).max(1);
        let available_height = output_height.saturating_sub(vertical_margins).max(1);

        let stretch_width = state.size.width == 0 && state.anchors.horizontal_opposite();
        let stretch_height = state.size.height == 0 && state.anchors.vertical_opposite();
        let width = if stretch_width {
            available_width
        } else {
            i64::from(state.size.width)
        }
        .clamp(1, output_width.max(1));
        let height = if stretch_height {
            available_height
        } else {
            i64::from(state.size.height)
        }
        .clamp(1, output_height.max(1));

        let x = if stretch_width {
            i64::from(rect.x).saturating_add(i64::from(margins.left))
        } else if state.anchors.horizontal_opposite() {
            i64::from(rect.x).saturating_add(output_width.saturating_sub(width) / 2)
        } else if state.anchors.left {
            i64::from(rect.x).saturating_add(i64::from(margins.left))
        } else if state.anchors.right {
            i64::from(rect.x)
                .saturating_add(output_width)
                .saturating_sub(width)
                .saturating_sub(i64::from(margins.right))
        } else {
            i64::from(rect.x).saturating_add(output_width.saturating_sub(width) / 2)
        };
        let y = if stretch_height {
            i64::from(rect.y).saturating_add(i64::from(margins.top))
        } else if state.anchors.vertical_opposite() {
            i64::from(rect.y).saturating_add(output_height.saturating_sub(height) / 2)
        } else if state.anchors.top {
            i64::from(rect.y).saturating_add(i64::from(margins.top))
        } else if state.anchors.bottom {
            i64::from(rect.y)
                .saturating_add(output_height)
                .saturating_sub(height)
                .saturating_sub(i64::from(margins.bottom))
        } else {
            i64::from(rect.y).saturating_add(output_height.saturating_sub(height) / 2)
        };

        LayerGeometry {
            x: x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            width: width as u32,
            height: height as u32,
        }
    }

    pub(in crate::compositor) fn recompute_layer_keyboard_focus(&mut self) {
        self.compliance_metrics
            .note_layer_surface_keyboard_focus_recomputation();
        let winner = self.active_exclusive_layer_surface_id();
        if let Some(winner) = winner {
            let Some(surface) = self.surface_resource_by_id(winner) else {
                return;
            };
            if !self.focused_surface_is_layer_surface() {
                self.last_application_keyboard_focus = self.focused_surface.clone();
            }
            self.exclusive_keyboard_layer_surface = Some(winner);
            self.focus_surface(surface.clone());
            layer_shell_debug_log(|| format!("focus_take surface={winner}"));
            return;
        }

        if self.exclusive_keyboard_layer_surface.take().is_some() {
            let previous = self
                .last_application_keyboard_focus
                .clone()
                .filter(Resource::is_alive)
                .filter(|surface| {
                    let root = self.root_surface_id_for_surface(compositor_surface_id(surface));
                    let Some(window_id) = self.window_id_for_surface(root) else {
                        return false;
                    };
                    !self.layer_surfaces.contains_key(&root)
                        && self.toplevel_surfaces.contains_key(&root)
                        && self.window(window_id).is_some_and(|window| {
                            window.is_workspace_managed()
                                && !window.state.is_minimized()
                                && self.window_is_visible_in_active_scene(window_id)
                        })
                });
            if let Some(previous) = previous {
                self.focus_surface(previous);
            } else {
                self.focused_surface = None;
                self.focused_window_id = None;
                self.clear_keyboard_focus();
                let _ = self.focus_topmost_renderable_toplevel();
            }
            layer_shell_debug_log(|| "focus_restore".to_string());
        }
    }

    pub(in crate::compositor) fn active_exclusive_layer_surface_id(&self) -> Option<u32> {
        self.layer_surfaces
            .iter()
            .filter(|(_, role)| {
                role.mapped
                    && role.committed.keyboard_interactivity == KeyboardInteractivity::Exclusive
                    && role.surface.is_alive()
                    && role.resource.is_session_lock() == self.session_lock.hides_content()
            })
            .max_by_key(|(_, role)| (role.committed.layer.scene_rank(), role.order))
            .map(|(surface_id, _)| *surface_id)
    }

    fn reorder_layer_surfaces_by_committed_stack(&mut self) {
        self.compliance_metrics
            .note_layer_surface_stack_reorder_pass();
        self.reorder_renderable_surfaces_by_committed_stack();
    }

    fn focused_surface_is_layer_surface(&self) -> bool {
        self.focused_surface.as_ref().is_some_and(|focused| {
            let root_id = self.root_surface_id_for_surface(compositor_surface_id(focused));
            self.layer_surfaces.contains_key(&root_id)
        })
    }

    pub(in crate::compositor) fn activate_ondemand_layer_surface(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        if self.active_exclusive_layer_surface_id().is_some() {
            return self.layer_surfaces.contains_key(&root_surface_id);
        }
        let Some(role) = self.layer_surfaces.get(&root_surface_id) else {
            return false;
        };
        if !role.mapped || role.committed.keyboard_interactivity != KeyboardInteractivity::OnDemand
        {
            return true;
        }
        let surface = role.surface.clone();
        self.last_application_keyboard_focus = self
            .focused_surface
            .clone()
            .filter(|focused| !same_surface_resource(focused, &surface));
        self.focus_surface(surface);
        true
    }

    pub(in crate::compositor) fn activate_layer_surface_from_activation(
        &mut self,
        root_surface_id: u32,
    ) -> bool {
        let Some(role) = self.layer_surfaces.get(&root_surface_id) else {
            return false;
        };
        if !role.mapped || role.committed.keyboard_interactivity != KeyboardInteractivity::OnDemand
        {
            return false;
        }
        self.activate_ondemand_layer_surface(root_surface_id)
    }

    pub(in crate::compositor) fn external_overlay_surface_ids(
        &self,
        lifecycle: &LifecycleSceneSample,
    ) -> Vec<u32> {
        let lifecycle_dock_roots = self.lifecycle_dock_root_ids(lifecycle);
        self.renderable_surfaces
            .iter()
            .filter(|surface| self.surface_is_visible_in_active_scene(surface.surface_id))
            .filter_map(|surface| {
                let root_id = self.root_surface_id_for_surface(surface.surface_id);
                self.layer_surfaces
                    .get(&root_id)
                    .is_some_and(|role| {
                        role.committed.layer == Layer::Overlay
                            || lifecycle_dock_roots.contains(&root_id)
                    })
                    .then_some(surface.surface_id)
            })
            .collect()
    }

    fn lifecycle_dock_root_ids(&self, lifecycle: &LifecycleSceneSample) -> HashSet<u32> {
        if lifecycle.samples.is_empty() {
            return HashSet::new();
        }

        let origins = render::surface_origins(&self.renderable_surfaces);
        self.layer_surfaces
            .iter()
            .filter(|(root_id, role)| {
                role.mapped
                    && role.namespace == "astrea-dock"
                    && role.committed.layer == Layer::Top
                    && self.surface_is_visible_in_active_scene(**root_id)
            })
            .filter_map(|(root_id, _)| {
                let bounds = self
                    .renderable_surfaces
                    .iter()
                    .zip(origins.iter().copied())
                    .filter(|(surface, _)| {
                        self.root_surface_id_for_surface(surface.surface_id) == *root_id
                    })
                    .filter_map(|(surface, (x, y))| {
                        PresentationRect::new(
                            f64::from(x),
                            f64::from(y),
                            f64::from(surface.width),
                            f64::from(surface.height),
                        )
                    })
                    .reduce(|bounds, surface| {
                        let right =
                            (bounds.x() + bounds.width()).max(surface.x() + surface.width());
                        let bottom =
                            (bounds.y() + bounds.height()).max(surface.y() + surface.height());
                        PresentationRect::new(
                            bounds.x().min(surface.x()),
                            bounds.y().min(surface.y()),
                            right - bounds.x().min(surface.x()),
                            bottom - bounds.y().min(surface.y()),
                        )
                        .expect("union of valid renderable surface bounds must be valid")
                    })?;
                // Only Squash disappears behind the Dock. The Lamp (Genie) flows
                // over it: its marker sorts above Top layers (see
                // `lifecycle_marker_scene_band`), so promoting the Dock above
                // every lifecycle visual would hide the end of the Genie.
                lifecycle
                    .samples
                    .iter()
                    .filter(|sample| sample.effect == LifecycleEffectKind::Squash)
                    .any(|sample| {
                        presentation_rects_intersect(bounds, sample.visual_group.anchor_rect)
                    })
                    .then_some(*root_id)
            })
            .collect()
    }
}

fn presentation_rects_intersect(left: PresentationRect, right: PresentationRect) -> bool {
    left.x() < right.x() + right.width()
        && right.x() < left.x() + left.width()
        && left.y() < right.y() + right.height()
        && right.y() < left.y() + left.height()
}

pub(super) fn layer_from_protocol(
    layer: WEnum<zwlr_layer_shell_v1::Layer>,
) -> Result<Layer, zwlr_layer_shell_v1::Error> {
    match layer {
        WEnum::Value(zwlr_layer_shell_v1::Layer::Background) => Ok(Layer::Background),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Bottom) => Ok(Layer::Bottom),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Top) => Ok(Layer::Top),
        WEnum::Value(zwlr_layer_shell_v1::Layer::Overlay) => Ok(Layer::Overlay),
        WEnum::Value(_) | WEnum::Unknown(_) => Err(zwlr_layer_shell_v1::Error::InvalidLayer),
    }
}

pub(super) fn anchors_from_protocol(
    anchors: WEnum<zwlr_layer_surface_v1::Anchor>,
) -> Option<LayerAnchors> {
    let WEnum::Value(anchors) = anchors else {
        return None;
    };
    Some(LayerAnchors {
        top: anchors.contains(zwlr_layer_surface_v1::Anchor::Top),
        bottom: anchors.contains(zwlr_layer_surface_v1::Anchor::Bottom),
        left: anchors.contains(zwlr_layer_surface_v1::Anchor::Left),
        right: anchors.contains(zwlr_layer_surface_v1::Anchor::Right),
    })
}

/// Maps a `set_exclusive_edge` argument. Zero clears the explicit edge; any
/// other value must name exactly one edge.
pub(super) fn exclusive_edge_from_protocol(
    edge: WEnum<zwlr_layer_surface_v1::Anchor>,
) -> Result<Option<ExclusiveEdge>, ()> {
    let WEnum::Value(edge) = edge else {
        return Err(());
    };
    use zwlr_layer_surface_v1::Anchor;
    if edge.is_empty() {
        return Ok(None);
    }
    if edge == Anchor::Top {
        Ok(Some(ExclusiveEdge::Top))
    } else if edge == Anchor::Bottom {
        Ok(Some(ExclusiveEdge::Bottom))
    } else if edge == Anchor::Left {
        Ok(Some(ExclusiveEdge::Left))
    } else if edge == Anchor::Right {
        Ok(Some(ExclusiveEdge::Right))
    } else {
        Err(())
    }
}

pub(super) fn keyboard_interactivity_from_protocol(
    keyboard_interactivity: WEnum<zwlr_layer_surface_v1::KeyboardInteractivity>,
) -> Result<KeyboardInteractivity, zwlr_layer_surface_v1::Error> {
    match keyboard_interactivity {
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::None) => {
            Ok(KeyboardInteractivity::None)
        }
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive) => {
            Ok(KeyboardInteractivity::Exclusive)
        }
        WEnum::Value(zwlr_layer_surface_v1::KeyboardInteractivity::OnDemand) => {
            Ok(KeyboardInteractivity::OnDemand)
        }
        WEnum::Value(_) | WEnum::Unknown(_) => {
            Err(zwlr_layer_surface_v1::Error::InvalidKeyboardInteractivity)
        }
    }
}

fn validate_layer_surface_size(state: LayerSurfaceCommitState) -> Result<(), String> {
    if state.size.width == 0 && !(state.anchors.left && state.anchors.right) {
        return Err("width 0 requires left and right anchors".to_string());
    }
    if state.size.height == 0 && !(state.anchors.top && state.anchors.bottom) {
        return Err("height 0 requires top and bottom anchors".to_string());
    }
    Ok(())
}

pub(super) fn layer_shell_debug_log(message: impl FnOnce() -> String) {
    if std::env::var_os("OBLIVION_ONE_LAYER_SHELL_DEBUG").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        let now_ms = crate::native::event_loop::monotonic_now_ns().map_or(0, |ns| ns / 1_000_000);
        eprintln!("oblivion-one layer-shell: t={now_ms} {}", message());
    }
}

#[cfg(test)]
mod exclusive_edge_tests {
    use super::*;

    fn state(anchors: LayerAnchors, edge: Option<ExclusiveEdge>) -> LayerSurfaceCommitState {
        LayerSurfaceCommitState {
            anchors,
            exclusive_zone: 30,
            exclusive_edge: edge,
            ..LayerSurfaceCommitState::default()
        }
    }

    #[test]
    fn explicit_edge_disambiguates_a_corner_anchor() {
        let corner = LayerAnchors {
            top: true,
            left: true,
            ..LayerAnchors::default()
        };
        assert_eq!(state(corner, None).exclusive_edge(), None);
        assert_eq!(
            state(corner, Some(ExclusiveEdge::Left)).exclusive_edge(),
            Some(ExclusiveEdge::Left)
        );
        assert_eq!(
            state(corner, Some(ExclusiveEdge::Top)).exclusive_edge(),
            Some(ExclusiveEdge::Top)
        );
    }

    #[test]
    fn deduced_edge_is_kept_without_an_explicit_edge() {
        let top_bar = LayerAnchors {
            top: true,
            left: true,
            right: true,
            ..LayerAnchors::default()
        };
        assert_eq!(
            state(top_bar, None).exclusive_edge(),
            Some(ExclusiveEdge::Top)
        );
    }

    #[test]
    fn explicit_edge_needs_a_positive_exclusive_zone() {
        let corner = LayerAnchors {
            bottom: true,
            right: true,
            ..LayerAnchors::default()
        };
        let mut no_zone = state(corner, Some(ExclusiveEdge::Right));
        no_zone.exclusive_zone = 0;
        assert_eq!(no_zone.exclusive_edge(), None);
    }
}
