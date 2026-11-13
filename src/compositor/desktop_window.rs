#![allow(dead_code)]

use std::io;

use crate::core::WindowId;
use crate::presentation_animation::PresentationRect;
use crate::presentation_animation::{PresentationClip, PresentationOpacity};
use crate::wm::{WindowDecorationPolicy, WindowManagementState, WorkspaceLocation};
use crate::xwayland::X11WindowHandle;
use crate::xwayland::xwm::{
    X11DecorationHints, X11Geometry, X11WindowSnapshot, X11WindowType, X11WindowTypes,
};

use super::{SurfacePlacement, WindowGeometry, WindowState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopWindowKind {
    Managed,
    OverrideRedirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X11DesktopRole {
    Toplevel,
    Dialog,
    AuxiliaryPopup,
    Notification,
    OverrideRedirect,
    AuxiliarySupport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X11PlacementPolicy {
    CompositorManaged,
    ClientPositioned,
    ParentRelative,
    OverrideRedirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DesktopStackLayer {
    Normal,
    Above,
    Popup,
    Notification,
    Overlay,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowMetadata {
    pub app_id: Option<String>,
    pub title: Option<String>,
    pub pid: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WindowConstraints {
    pub min_width: Option<u32>,
    pub min_height: Option<u32>,
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub base_width: Option<u32>,
    pub base_height: Option<u32>,
    pub width_increment: Option<u32>,
    pub height_increment: Option<u32>,
    pub min_aspect: Option<f64>,
    pub max_aspect: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowRelationships {
    pub parent: Option<WindowId>,
    pub transient_for: Option<WindowId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct XdgWindowHandle {
    pub(crate) root_surface_id: u32,
}

impl XdgWindowHandle {
    pub(crate) const fn new(root_surface_id: u32) -> Self {
        Self { root_surface_id }
    }

    pub(crate) const fn root_surface_id(self) -> u32 {
        self.root_surface_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowBackend {
    Xdg(XdgWindowHandle),
    X11(X11WindowHandle),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct X11GeometryState {
    pub(super) client: X11Geometry,
    pub(super) frame: WindowGeometry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor) enum X11GeometryAuthoritySource {
    InitialManage,
    ClientConfigureRequest,
    ConfigureNotify,
    WindowMode,
    InteractiveMove,
    InteractiveResize,
    TiledLayout,
    PlacementMigration,
    CompositorPolicy,
}

impl X11GeometryAuthoritySource {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::InitialManage => "initial_manage",
            Self::ClientConfigureRequest => "client_configure_request",
            Self::ConfigureNotify => "configure_notify",
            Self::WindowMode => "window_mode",
            Self::InteractiveMove => "interactive_move",
            Self::InteractiveResize => "interactive_resize",
            Self::TiledLayout => "tiled_layout",
            Self::PlacementMigration => "placement_migration",
            Self::CompositorPolicy => "compositor_policy",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DesktopWindow {
    pub id: WindowId,
    pub root_surface_id: u32,
    pub(crate) canonical_opacity: PresentationOpacity,
    pub(crate) canonical_clip: PresentationClip,
    pub backend: WindowBackend,
    pub(crate) x11_surface_id: Option<u32>,
    pub kind: DesktopWindowKind,
    pub x11_role: Option<X11DesktopRole>,
    pub x11_placement_policy: Option<X11PlacementPolicy>,
    pub(crate) stack_layer: DesktopStackLayer,
    pub x11_window_types: X11WindowTypes,
    pub x11_decoration_hints: X11DecorationHints,
    pub x11_accepts_input: Option<bool>,
    pub x11_transient_for: Option<X11WindowHandle>,
    pub(super) x11_geometry: Option<X11GeometryState>,
    /// Materialized output-space client rectangle for this X11 window. It is
    /// independent of XWayland surface identity and placement representation.
    pub(super) x11_materialized_client_rect: Option<PresentationRect>,
    pub metadata: WindowMetadata,
    /// An XDG toplevel whose Wayland client proxies X11 windows (such as
    /// xwayland-satellite), so policy meant for XWayland applies to it.
    pub(crate) x11_proxy_client: bool,
    pub constraints: WindowConstraints,
    pub relationships: WindowRelationships,
    pub(crate) management: Option<WindowManagementState>,
    pub(crate) decoration_policy: WindowDecorationPolicy,
    pub(crate) floating_geometry: Option<WindowGeometry>,
    pub state: WindowState,
    pub(crate) last_focus_serial: u64,
}

impl DesktopWindow {
    pub(crate) fn is_workspace_managed(&self) -> bool {
        match self.backend {
            WindowBackend::Xdg(_) => self.kind == DesktopWindowKind::Managed,
            WindowBackend::X11(_) => {
                self.kind == DesktopWindowKind::Managed && self.is_normal_x11_role()
            }
        }
    }

    pub(crate) fn refresh_workspace_membership(&mut self, location: WorkspaceLocation) {
        if self.is_workspace_managed() {
            if self.management.is_none() {
                self.management = Some(WindowManagementState::new(location));
            }
        } else {
            self.management = None;
        }
    }

    pub(crate) fn is_normal_x11_role(&self) -> bool {
        matches!(
            self.x11_role,
            None | Some(X11DesktopRole::Toplevel | X11DesktopRole::Dialog)
        )
    }

    pub(crate) fn is_auxiliary_x11_role(&self) -> bool {
        matches!(
            self.x11_role,
            Some(
                X11DesktopRole::AuxiliaryPopup
                    | X11DesktopRole::Notification
                    | X11DesktopRole::OverrideRedirect
                    | X11DesktopRole::AuxiliarySupport
            )
        )
    }

    pub(crate) fn participates_in_x11_transient_family(&self) -> bool {
        matches!(self.backend, WindowBackend::X11(_))
            && self.x11_role != Some(X11DesktopRole::OverrideRedirect)
    }

    pub(crate) fn new_xdg(id: WindowId, root_surface_id: u32) -> Self {
        Self {
            id,
            root_surface_id,
            canonical_opacity: PresentationOpacity::OPAQUE,
            canonical_clip: PresentationClip::Unbounded,
            backend: WindowBackend::Xdg(XdgWindowHandle::new(root_surface_id)),
            x11_surface_id: None,
            kind: DesktopWindowKind::Managed,
            x11_role: None,
            x11_placement_policy: None,
            stack_layer: DesktopStackLayer::Normal,
            x11_window_types: X11WindowTypes::default(),
            x11_decoration_hints: X11DecorationHints::default(),
            x11_accepts_input: None,
            x11_transient_for: None,
            x11_geometry: None,
            x11_materialized_client_rect: None,
            metadata: WindowMetadata::default(),
            x11_proxy_client: false,
            constraints: WindowConstraints::default(),
            relationships: WindowRelationships::default(),
            management: None,
            decoration_policy: WindowDecorationPolicy::ClientPreference,
            floating_geometry: None,
            state: WindowState::default(),
            last_focus_serial: 0,
        }
    }

    pub(crate) fn new_x11(id: WindowId, snapshot: X11WindowSnapshot) -> Self {
        let geometry = snapshot.geometry;
        let role = classify_x11_role(
            snapshot.kind,
            &snapshot.window_types,
            snapshot.transient_for.is_some(),
            snapshot.override_redirect,
        );
        Self {
            id,
            root_surface_id: snapshot.surface_id,
            canonical_opacity: PresentationOpacity::OPAQUE,
            canonical_clip: PresentationClip::Unbounded,
            backend: WindowBackend::X11(snapshot.handle),
            x11_surface_id: Some(snapshot.surface_id),
            kind: snapshot.kind,
            x11_role: Some(role),
            x11_placement_policy: Some(x11_placement_policy(role)),
            stack_layer: x11_stack_layer(role),
            x11_window_types: snapshot.window_types,
            x11_decoration_hints: snapshot.decoration_hints,
            x11_accepts_input: snapshot.accepts_input,
            x11_transient_for: snapshot.transient_for,
            x11_geometry: Some(X11GeometryState {
                client: geometry,
                frame: WindowGeometry::new(
                    SurfacePlacement::absolute_root_at(geometry.x, geometry.y),
                    geometry.width.max(1),
                    geometry.height.max(1),
                ),
            }),
            x11_materialized_client_rect: PresentationRect::new(
                f64::from(geometry.x),
                f64::from(geometry.y),
                f64::from(geometry.width.max(1)),
                f64::from(geometry.height.max(1)),
            ),
            metadata: snapshot.metadata,
            x11_proxy_client: false,
            constraints: snapshot.constraints,
            relationships: WindowRelationships::default(),
            management: None,
            decoration_policy: WindowDecorationPolicy::ClientPreference,
            floating_geometry: None,
            state: WindowState::default(),
            last_focus_serial: 0,
        }
    }

    pub(crate) const fn canonical_opacity(&self) -> PresentationOpacity {
        self.canonical_opacity
    }

    pub(crate) fn set_canonical_opacity(&mut self, opacity: PresentationOpacity) {
        self.canonical_opacity = opacity;
    }

    pub(crate) const fn canonical_clip(&self) -> PresentationClip {
        self.canonical_clip
    }

    pub(crate) fn set_canonical_clip(&mut self, clip: PresentationClip) {
        self.canonical_clip = clip;
    }
}

pub(crate) const fn x11_placement_policy(role: X11DesktopRole) -> X11PlacementPolicy {
    match role {
        X11DesktopRole::Toplevel => X11PlacementPolicy::CompositorManaged,
        X11DesktopRole::Dialog => X11PlacementPolicy::ParentRelative,
        X11DesktopRole::AuxiliaryPopup | X11DesktopRole::Notification => {
            X11PlacementPolicy::ClientPositioned
        }
        X11DesktopRole::OverrideRedirect => X11PlacementPolicy::OverrideRedirect,
        X11DesktopRole::AuxiliarySupport => X11PlacementPolicy::ClientPositioned,
    }
}

pub(crate) const fn x11_stack_layer(role: X11DesktopRole) -> DesktopStackLayer {
    match role {
        X11DesktopRole::Toplevel | X11DesktopRole::Dialog => DesktopStackLayer::Normal,
        X11DesktopRole::AuxiliaryPopup => DesktopStackLayer::Popup,
        X11DesktopRole::Notification => DesktopStackLayer::Notification,
        X11DesktopRole::OverrideRedirect | X11DesktopRole::AuxiliarySupport => {
            DesktopStackLayer::Overlay
        }
    }
}

pub(crate) fn classify_x11_role(
    kind: DesktopWindowKind,
    window_types: &X11WindowTypes,
    transient_for: bool,
    override_redirect: bool,
) -> X11DesktopRole {
    if override_redirect || kind == DesktopWindowKind::OverrideRedirect {
        return X11DesktopRole::OverrideRedirect;
    }
    match window_types.preferred_supported_type() {
        Some(
            X11WindowType::Menu
            | X11WindowType::PopupMenu
            | X11WindowType::DropdownMenu
            | X11WindowType::Tooltip
            | X11WindowType::Combo
            | X11WindowType::Dnd,
        ) => X11DesktopRole::AuxiliaryPopup,
        Some(X11WindowType::Notification) => X11DesktopRole::Notification,
        Some(
            X11WindowType::Dialog
            | X11WindowType::Utility
            | X11WindowType::Splash
            | X11WindowType::Toolbar,
        ) => X11DesktopRole::Dialog,
        Some(X11WindowType::Dock | X11WindowType::Desktop) => X11DesktopRole::AuxiliarySupport,
        Some(X11WindowType::Normal) | Some(X11WindowType::Other(_)) | None if transient_for => {
            X11DesktopRole::Dialog
        }
        Some(X11WindowType::Normal) | Some(X11WindowType::Other(_)) | None => {
            X11DesktopRole::Toplevel
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopWindowError {
    DuplicateWindowId,
    DuplicateRootSurface,
    UnknownWindow,
    WindowIdExhausted,
}

impl std::fmt::Display for DesktopWindowError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::DuplicateWindowId => "desktop window id already exists",
            Self::DuplicateRootSurface => "root surface already belongs to a desktop window",
            Self::UnknownWindow => "desktop window does not exist",
            Self::WindowIdExhausted => "desktop window identity exhausted",
        })
    }
}

impl std::error::Error for DesktopWindowError {}

impl From<DesktopWindowError> for io::Error {
    fn from(error: DesktopWindowError) -> Self {
        io::Error::other(error)
    }
}

/// Whether the process `pid` is an X11-to-Wayland proxy whose toplevels are
/// X11 windows (xwayland-satellite).
pub(crate) fn pid_is_x11_proxy(pid: u32) -> bool {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().starts_with("xwayland-satellite"))
        })
        .unwrap_or(false)
}
