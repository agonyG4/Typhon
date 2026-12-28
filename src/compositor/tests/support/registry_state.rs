#![allow(unused_imports)]
use super::super::*;
use super::{
    client_setup::*, clipboard_dmabuf::*, frame_buffer_client::*, input_client::*,
    locked_relative::*, output_bindings::*, server_runtime::*, subsurface_client::*, window_ops::*,
};
use crate::compositor::popup::XdgWindowGeometry;
use crate::compositor::subsurface::{SubsurfaceRelationshipId, SubsurfaceRelationshipPhase};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1 as client_ext_background_effect_manager_v1;
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1 as client_wp_content_type_manager_v1,
    wp_content_type_v1 as client_wp_content_type_v1,
};
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1 as client_wp_tearing_control_manager_v1,
    wp_tearing_control_v1 as client_wp_tearing_control_v1,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1 as client_zxdg_decoration_manager_v1,
    zxdg_toplevel_decoration_v1 as client_zxdg_toplevel_decoration_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1 as client_zxdg_output_manager_v1,
    zxdg_output_v1 as client_zxdg_output_v1,
};
use wayland_protocols::xwayland::shell::v1::client::xwayland_shell_v1 as client_xwayland_shell_v1;
use wayland_protocols::xwayland::shell::v1::client::xwayland_surface_v1 as client_xwayland_surface_v1;

use crate::astrea_effects::client::{
    astrea_effects_manager_v1 as client_astrea_effects_manager_v1,
    astrea_surface_effect_v1 as client_astrea_surface_effect_v1,
};

#[path = "registry_pointer.rs"]
mod registry_pointer;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) enum TestWaylandEvent {
    DataOffer,
    DataOfferMime(String),
    DataDeviceEnter { surface_id: u32 },
    DataDeviceLeave,
    DataDeviceMotion,
    DataDeviceDrop,
    PointerEnter { surface_id: u32 },
    PointerLeave { surface_id: u32 },
    PointerMotion,
    PointerButtonPressed,
    PointerButtonReleased,
    PointerAxis,
    PointerAxisSource,
    PointerAxisDiscrete,
    PointerAxisValue120,
    PointerAxisStop,
    PointerFrame,
    RelativeMotion,
    SelectionSome,
    SelectionNone,
    KeyboardEnter { surface_id: u32 },
    KeyboardLeave { surface_id: u32 },
    KeyboardModifiers,
}

#[derive(Default)]
pub(in crate::compositor::tests) struct RegistryTestState {
    /// ext-foreign-toplevel-list handles with their event logs, in order.
    pub(in crate::compositor::tests) ext_toplevel_handles: Vec<(
        wayland_client::backend::ObjectId,
        std::sync::Arc<dyn std::any::Any + Send + Sync>,
    )>,
    pub(in crate::compositor::tests) frame_done: bool,
    pub(in crate::compositor::tests) outside_press_ready: bool,
    pub(in crate::compositor::tests) outside_press_count: usize,
    pub(in crate::compositor::tests) frame_done_time: Option<u32>,
    pub(in crate::compositor::tests) frame_done_callbacks: Vec<u32>,
    pub(in crate::compositor::tests) tracked_frame_callback_id: Option<u32>,
    pub(in crate::compositor::tests) frame_completion_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) keyboard_key: bool,
    pub(in crate::compositor::tests) keyboard_key_serial: Option<u32>,
    pub(in crate::compositor::tests) keyboard_enter_serial: Option<u32>,
    pub(in crate::compositor::tests) keyboard_keys: Vec<u32>,
    pub(in crate::compositor::tests) keyboard_keymap: bool,
    pub(in crate::compositor::tests) keyboard_keymap_bytes: Vec<u8>,
    pub(in crate::compositor::tests) keyboard_keymap_size: u32,
    pub(in crate::compositor::tests) keyboard_mods_depressed: Vec<u32>,
    pub(in crate::compositor::tests) keyboard_mods_latched: Vec<u32>,
    pub(in crate::compositor::tests) keyboard_mods_locked: Vec<u32>,
    pub(in crate::compositor::tests) keyboard_groups: Vec<u32>,
    pub(in crate::compositor::tests) keyboard_repeat_info: bool,
    pub(in crate::compositor::tests) keyboard_repeat_rates: Vec<i32>,
    pub(in crate::compositor::tests) keyboard_repeat_delays: Vec<i32>,
    pub(in crate::compositor::tests) pointer_enter: bool,
    pub(in crate::compositor::tests) pointer_enter_count: usize,
    pub(in crate::compositor::tests) pointer_leave_count: usize,
    pub(in crate::compositor::tests) pointer_enter_serial: Option<u32>,
    pub(in crate::compositor::tests) pointer_enter_serials: Vec<(u32, u32)>,
    pub(in crate::compositor::tests) pointer_motion: bool,
    pub(in crate::compositor::tests) pointer_motion_count: usize,
    pub(in crate::compositor::tests) pointer_button: bool,
    pub(in crate::compositor::tests) pointer_button_serial: Option<u32>,
    pub(in crate::compositor::tests) pointer_enter_surface_id: Option<u32>,
    pub(in crate::compositor::tests) pointer_button_surface_id: Option<u32>,
    pub(in crate::compositor::tests) pointer_button_surface_ids: Vec<u32>,
    pub(in crate::compositor::tests) pointer_axis: bool,
    pub(in crate::compositor::tests) pointer_vertical_axis: Option<f64>,
    pub(in crate::compositor::tests) pointer_horizontal_axis: Option<f64>,
    pub(in crate::compositor::tests) pointer_axis_sources: Vec<u32>,
    pub(in crate::compositor::tests) pointer_axis_value120: Vec<(u32, i32)>,
    pub(in crate::compositor::tests) pointer_axis_discrete: Vec<(u32, i32)>,
    pub(in crate::compositor::tests) pointer_axis_stops: Vec<(u32, u32)>,
    pub(in crate::compositor::tests) pointer_axis_times: Vec<u32>,
    pub(in crate::compositor::tests) pointer_frame_count: usize,
    pub(in crate::compositor::tests) pointer_frame_resource_ids: Vec<u32>,
    pub(in crate::compositor::tests) pointer_enter_frame_count: usize,
    pub(in crate::compositor::tests) pointer_enter_without_frame_count: usize,
    pub(in crate::compositor::tests) pointer_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) pointer_warp_resource_ids: Vec<u32>,
    pub(in crate::compositor::tests) pointer_motion_resource_ids: Vec<u32>,
    pub(in crate::compositor::tests) pointer_surface_x: Option<f64>,
    pub(in crate::compositor::tests) pointer_surface_y: Option<f64>,
    pub(in crate::compositor::tests) relative_motion_count: usize,
    pub(in crate::compositor::tests) relative_motion_utime: Option<u64>,
    pub(in crate::compositor::tests) relative_motion_dx: Option<f64>,
    pub(in crate::compositor::tests) relative_motion_dy: Option<f64>,
    pub(in crate::compositor::tests) relative_motion_dx_unaccel: Option<f64>,
    pub(in crate::compositor::tests) relative_motion_dy_unaccel: Option<f64>,
    pub(in crate::compositor::tests) relative_motion_resource_ids: Vec<u32>,
    pub(in crate::compositor::tests) sdl_pending_relative_motion_count: usize,
    pub(in crate::compositor::tests) sdl_camera_motion_count: usize,
    pub(in crate::compositor::tests) locked_count: usize,
    pub(in crate::compositor::tests) unlocked_count: usize,
    pub(in crate::compositor::tests) confined_count: usize,
    pub(in crate::compositor::tests) unconfined_count: usize,
    pub(in crate::compositor::tests) parent_surface_id: Option<u32>,
    pub(in crate::compositor::tests) child_surface_id: Option<u32>,
    pub(in crate::compositor::tests) second_child_surface_id: Option<u32>,
    pub(in crate::compositor::tests) keyboard_enter_surface_id: Option<u32>,
    pub(in crate::compositor::tests) keyboard_enter_count: usize,
    pub(in crate::compositor::tests) keyboard_leave_count: usize,
    pub(in crate::compositor::tests) keyboard_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) event_timeline: Vec<TestWaylandEvent>,
    pub(in crate::compositor::tests) shortcut_inhibitor_active_count: usize,
    pub(in crate::compositor::tests) shortcut_inhibitor_inactive_count: usize,
    pub(in crate::compositor::tests) surface_enter_count: usize,
    pub(in crate::compositor::tests) surface_leave_count: usize,
    pub(in crate::compositor::tests) surface_enter_output_ids: Vec<u32>,
    pub(in crate::compositor::tests) surface_leave_output_ids: Vec<u32>,
    pub(in crate::compositor::tests) surface_enter_surface_ids: Vec<u32>,
    pub(in crate::compositor::tests) surface_leave_surface_ids: Vec<u32>,
    pub(in crate::compositor::tests) preferred_buffer_scales: Vec<i32>,
    pub(in crate::compositor::tests) preferred_buffer_transforms: Vec<client_wl_output::Transform>,
    pub(in crate::compositor::tests) surface_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) seat_has_keyboard: bool,
    pub(in crate::compositor::tests) output_done: bool,
    pub(in crate::compositor::tests) output_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) xdg_logical_position: Option<(i32, i32)>,
    pub(in crate::compositor::tests) xdg_logical_size: Option<(i32, i32)>,
    pub(in crate::compositor::tests) xdg_name: Option<String>,
    pub(in crate::compositor::tests) xdg_description: Option<String>,
    pub(in crate::compositor::tests) output_mode_count: usize,
    pub(in crate::compositor::tests) output_scale_count: usize,
    pub(in crate::compositor::tests) output_name: bool,
    pub(in crate::compositor::tests) output_physical_size: (i32, i32),
    pub(in crate::compositor::tests) output_description: bool,
    pub(in crate::compositor::tests) output_width: i32,
    pub(in crate::compositor::tests) output_height: i32,
    pub(in crate::compositor::tests) output_refresh_millihertz: i32,
    pub(in crate::compositor::tests) seat_name: bool,
    pub(in crate::compositor::tests) seat_has_pointer: bool,
    pub(in crate::compositor::tests) surface_configured: bool,
    pub(in crate::compositor::tests) surface_configure_count: usize,
    pub(in crate::compositor::tests) surface_configure_serials: Vec<u32>,
    pub(in crate::compositor::tests) suppress_xdg_surface_ack: bool,
    pub(in crate::compositor::tests) suppress_xdg_surface_commit: bool,
    pub(in crate::compositor::tests) layer_surface_configured: bool,
    pub(in crate::compositor::tests) layer_surface_configure_count: usize,
    pub(in crate::compositor::tests) layer_surface_configure_serials: Vec<u32>,
    pub(in crate::compositor::tests) layer_surface_configures: Vec<(u32, u32, u32)>,
    pub(in crate::compositor::tests) layer_surface_width: u32,
    pub(in crate::compositor::tests) layer_surface_height: u32,
    pub(in crate::compositor::tests) layer_surface_closed: bool,
    pub(in crate::compositor::tests) suppress_layer_surface_ack: bool,
    pub(in crate::compositor::tests) popup_configured: bool,
    pub(in crate::compositor::tests) popup_configure_count: usize,
    pub(in crate::compositor::tests) popup_repositioned_token: Option<u32>,
    pub(in crate::compositor::tests) popup_x: i32,
    pub(in crate::compositor::tests) popup_y: i32,
    pub(in crate::compositor::tests) popup_width: i32,
    pub(in crate::compositor::tests) popup_height: i32,
    pub(in crate::compositor::tests) popup_done: bool,
    pub(in crate::compositor::tests) configured_before_initial_commit: bool,
    pub(in crate::compositor::tests) configured_after_initial_commit: bool,
    pub(in crate::compositor::tests) toplevel_configured: bool,
    pub(in crate::compositor::tests) toplevel_configure_count: usize,
    pub(in crate::compositor::tests) toplevel_wm_capabilities_count: usize,
    pub(in crate::compositor::tests) toplevel_wm_capabilities: Vec<u32>,
    pub(in crate::compositor::tests) toplevel_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) decoration_configure_count: usize,
    pub(in crate::compositor::tests) decoration_configure_modes: Vec<u32>,
    pub(in crate::compositor::tests) toplevel_width: i32,
    pub(in crate::compositor::tests) toplevel_height: i32,
    pub(in crate::compositor::tests) toplevel_states: Vec<u8>,
    pub(in crate::compositor::tests) dmabuf_modifier: bool,
    pub(in crate::compositor::tests) dmabuf_failed: bool,
    pub(in crate::compositor::tests) dmabuf_created: bool,
    pub(in crate::compositor::tests) dmabuf_feedback_main_device: bool,
    pub(in crate::compositor::tests) dmabuf_feedback_format_table: bool,
    pub(in crate::compositor::tests) dmabuf_feedback_format_table_size: u32,
    pub(in crate::compositor::tests) dmabuf_feedback_tranche_formats: bool,
    pub(in crate::compositor::tests) dmabuf_feedback_tranche_targets: Vec<Vec<u8>>,
    pub(in crate::compositor::tests) dmabuf_feedback_tranche_scanout: Vec<bool>,
    pub(in crate::compositor::tests) dmabuf_feedback_tranche_sampling: Vec<bool>,
    pub(in crate::compositor::tests) dmabuf_feedback_tranche_indices: Vec<Vec<u8>>,
    pub(in crate::compositor::tests) dmabuf_feedback_done: bool,
    pub(in crate::compositor::tests) wl_drm_device: bool,
    pub(in crate::compositor::tests) wl_drm_capabilities: bool,
    pub(in crate::compositor::tests) wl_drm_format: bool,
    pub(in crate::compositor::tests) wl_drm_authenticated: bool,
    pub(in crate::compositor::tests) buffer_release_count: usize,
    pub(in crate::compositor::tests) buffer_release_ids: Vec<u32>,
    pub(in crate::compositor::tests) presentation_presented_count: usize,
    pub(in crate::compositor::tests) presentation_discarded_count: usize,
    pub(in crate::compositor::tests) presentation_feedback_event_log: Vec<(u32, &'static str)>,
    pub(in crate::compositor::tests) presentation_kind:
        Option<client_wp_presentation_feedback::Kind>,
    pub(in crate::compositor::tests) presentation_clock_id: Option<u32>,
    pub(in crate::compositor::tests) presentation_timestamp: Option<(u32, u32, u32)>,
    pub(in crate::compositor::tests) presentation_sequence: Option<(u32, u32)>,
    pub(in crate::compositor::tests) fractional_preferred_scales: Vec<u32>,
    pub(in crate::compositor::tests) data_device_selection_offer:
        Option<client_wl_data_offer::WlDataOffer>,
    pub(in crate::compositor::tests) data_device_selection_offers:
        Vec<(u32, Option<client_wl_data_offer::WlDataOffer>)>,
    pub(in crate::compositor::tests) data_device_selection_events: Vec<bool>,
    pub(in crate::compositor::tests) data_device_enter_count: usize,
    pub(in crate::compositor::tests) data_device_leave_count: usize,
    pub(in crate::compositor::tests) data_device_motion_count: usize,
    pub(in crate::compositor::tests) data_device_drop_count: usize,
    pub(in crate::compositor::tests) data_device_enter_serial: Option<u32>,
    pub(in crate::compositor::tests) data_device_enter_surface_id: Option<u32>,
    pub(in crate::compositor::tests) data_device_enter_x: Option<f64>,
    pub(in crate::compositor::tests) data_device_enter_y: Option<f64>,
    pub(in crate::compositor::tests) data_device_drag_offer:
        Option<client_wl_data_offer::WlDataOffer>,
    pub(in crate::compositor::tests) data_offer_mime_types: Vec<String>,
    pub(in crate::compositor::tests) data_offer_source_actions: Vec<u32>,
    pub(in crate::compositor::tests) data_offer_actions: Vec<u32>,
    pub(in crate::compositor::tests) data_source_send_mime_types: Vec<String>,
    pub(in crate::compositor::tests) clipboard_payload: Option<Vec<u8>>,
    pub(in crate::compositor::tests) data_source_target_mime_types: Vec<Option<String>>,
    pub(in crate::compositor::tests) data_source_actions: Vec<u32>,
    pub(in crate::compositor::tests) data_source_dnd_drop_performed_count: usize,
    pub(in crate::compositor::tests) data_source_dnd_finished_count: usize,
    pub(in crate::compositor::tests) data_source_cancelled_count: usize,
    pub(in crate::compositor::tests) data_source_cancelled: bool,
    pub(in crate::compositor::tests) primary_selection_events: Vec<bool>,
    pub(in crate::compositor::tests) primary_selection_offer:
        Option<client_zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    pub(in crate::compositor::tests) primary_selection_offers: Vec<(
        u32,
        Option<client_zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1>,
    )>,
    pub(in crate::compositor::tests) primary_offer_mime_types: Vec<String>,
    pub(in crate::compositor::tests) primary_source_send_mime_types: Vec<String>,
    pub(in crate::compositor::tests) primary_source_cancelled_count: usize,
    pub(in crate::compositor::tests) data_control_selection_events: Vec<bool>,
    pub(in crate::compositor::tests) data_control_primary_selection_events: Vec<bool>,
    pub(in crate::compositor::tests) data_control_clipboard_offer:
        Option<client_ext_data_control_offer_v1::ExtDataControlOfferV1>,
    pub(in crate::compositor::tests) data_control_clipboard_offers: Vec<(
        u32,
        Option<client_ext_data_control_offer_v1::ExtDataControlOfferV1>,
    )>,
    pub(in crate::compositor::tests) data_control_primary_offer:
        Option<client_ext_data_control_offer_v1::ExtDataControlOfferV1>,
    pub(in crate::compositor::tests) data_control_primary_offers: Vec<(
        u32,
        Option<client_ext_data_control_offer_v1::ExtDataControlOfferV1>,
    )>,
    pub(in crate::compositor::tests) data_control_offer_mime_types: Vec<String>,
    pub(in crate::compositor::tests) data_control_source_send_mime_types: Vec<String>,
    pub(in crate::compositor::tests) data_control_source_cancelled_count: usize,
    pub(in crate::compositor::tests) activation_token_done: Option<String>,
    pub(in crate::compositor::tests) astrea_shortcut_pressed_count: usize,
    pub(in crate::compositor::tests) astrea_shortcut_pressed_serials: Vec<u32>,
    pub(in crate::compositor::tests) astrea_shortcut_pressed_timestamps: Vec<u32>,
    pub(in crate::compositor::tests) astrea_shortcut_cancelled_count: usize,
    pub(in crate::compositor::tests) astrea_shortcut_cancelled_serials: Vec<u32>,
    pub(in crate::compositor::tests) astrea_shortcut_registered_serials: Vec<u32>,
    pub(in crate::compositor::tests) astrea_shortcut_rejected: Vec<(u32, u32)>,
    pub(in crate::compositor::tests) astrea_shortcut_events: Vec<AstreaShortcutEventRecord>,
    pub(in crate::compositor::tests) background_effect_capabilities: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct ClipboardStateSnapshot {
    pub(in crate::compositor::tests) active_source: bool,
    pub(in crate::compositor::tests) generation: u64,
    pub(in crate::compositor::tests) mutation_epoch: u64,
    pub(in crate::compositor::tests) primary_generation: u64,
    pub(in crate::compositor::tests) primary_mutation_epoch: u64,
    pub(in crate::compositor::tests) clipboard_broker_offer_count: usize,
    pub(in crate::compositor::tests) primary_broker_offer_count: usize,
    pub(in crate::compositor::tests) source_count: usize,
    pub(in crate::compositor::tests) offer_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) enum AstreaShortcutEventRecord {
    Pressed { serial: u32, timestamp: u32 },
    Repeated { serial: u32, timestamp: u32 },
    Released { serial: u32, timestamp: u32 },
    Cancelled { serial: u32 },
    Registered { serial: u32 },
    Rejected { serial: u32, reason: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct XdgRoleSnapshot {
    pub(in crate::compositor::tests) surface_id: u32,
    pub(in crate::compositor::tests) surface_registered: bool,
    pub(in crate::compositor::tests) configured: bool,
    pub(in crate::compositor::tests) toplevel_count: usize,
    pub(in crate::compositor::tests) toplevel_registered: bool,
    pub(in crate::compositor::tests) popup_count: usize,
    pub(in crate::compositor::tests) popup_node_count: usize,
    pub(in crate::compositor::tests) popup_grab_active: bool,
    pub(in crate::compositor::tests) window_geometry_present: bool,
    pub(in crate::compositor::tests) placement: Option<SurfacePlacement>,
    pub(in crate::compositor::tests) permanent_role: Option<PermanentSurfaceRole>,
    pub(in crate::compositor::tests) xdg_association: bool,
    pub(in crate::compositor::tests) toplevel_has_app_id: bool,
    pub(in crate::compositor::tests) toplevel_has_title: bool,
    pub(in crate::compositor::tests) toplevel_has_non_default_constraints: bool,
    pub(in crate::compositor::tests) toplevel_mode: Option<ToplevelMode>,
    pub(in crate::compositor::tests) popup_parent_surface_id: Option<u32>,
    pub(in crate::compositor::tests) pending_surface_tree_transactions: usize,
    pub(in crate::compositor::tests) current_surface_buffer: bool,
    pub(in crate::compositor::tests) renderable_surface: bool,
    pub(in crate::compositor::tests) role_destroyed_pending_commits_retired: u64,
    pub(in crate::compositor::tests) role_destroyed_pending_trees_retired: u64,
    pub(in crate::compositor::tests) role_destroyed_acquire_watches_cancelled: u64,
    pub(in crate::compositor::tests) reassociation_blocked_stale_work: u64,
    pub(in crate::compositor::tests) subsurface_relationship_phase:
        Option<SubsurfaceRelationshipPhase>,
    pub(in crate::compositor::tests) subsurface_parent_is_mapped: bool,
    pub(in crate::compositor::tests) subsurface_can_map: bool,
    pub(in crate::compositor::tests) subsurface_content_is_inactive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct RolelessParentSubsurfaceSnapshots {
    pub(in crate::compositor::tests) after_parent_roleless_commit: XdgRoleSnapshot,
    pub(in crate::compositor::tests) after_child_commit: XdgRoleSnapshot,
    pub(in crate::compositor::tests) after_parent_relationship_commit: XdgRoleSnapshot,
    pub(in crate::compositor::tests) child_after_parent_relationship_commit: XdgRoleSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct RolelessParentMappingSnapshots {
    pub(in crate::compositor::tests) after_child_relationship_commit:
        Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_child_replacement: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent_becomes_mapped: Vec<RenderableSurfaceSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct SubsurfaceTreeContentSnapshots {
    pub(in crate::compositor::tests) parent: XdgRoleSnapshot,
    pub(in crate::compositor::tests) child: XdgRoleSnapshot,
    pub(in crate::compositor::tests) grandchild: XdgRoleSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct SubsurfaceUnmapRemapSnapshots {
    pub(in crate::compositor::tests) before_parent_null: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_parent_null: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_hidden_child_replacement: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_parent_remap: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_child_null: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_child_remap: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) before_parent_null_renderables: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent_null_renderables: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_hidden_child_replacement_renderables:
        Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent_remap_renderables: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_child_null_renderables: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_child_remap_renderables: Vec<RenderableSurfaceSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct InactiveDescendantSnapshots {
    pub(in crate::compositor::tests) before_parent_null: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_parent_null: SubsurfaceTreeContentSnapshots,
    pub(in crate::compositor::tests) after_parent_remap: SubsurfaceTreeContentSnapshots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct SurfaceBufferOwnershipSnapshot {
    pub(in crate::compositor::tests) current_surface_buffer: bool,
    pub(in crate::compositor::tests) current_buffer_id: Option<u64>,
    pub(in crate::compositor::tests) current_commit_sequence: Option<u64>,
    pub(in crate::compositor::tests) active_dmabuf: bool,
    pub(in crate::compositor::tests) pending_dmabuf_releases: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct LayerSurfaceLifecycleSnapshot {
    pub(in crate::compositor::tests) mapped: bool,
    pub(in crate::compositor::tests) order: u64,
    pub(in crate::compositor::tests) layer_rank: u8,
    pub(in crate::compositor::tests) geometry: Option<(i32, i32, u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct DmabufSubsurfaceOwnershipSnapshots {
    pub(in crate::compositor::tests) before_parent_null: SurfaceBufferOwnershipSnapshot,
    pub(in crate::compositor::tests) before_parent_null_child: SurfaceBufferOwnershipSnapshot,
    pub(in crate::compositor::tests) after_parent_null: SurfaceBufferOwnershipSnapshot,
    pub(in crate::compositor::tests) after_parent_null_child: SurfaceBufferOwnershipSnapshot,
    pub(in crate::compositor::tests) after_child_null: SurfaceBufferOwnershipSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct RenderableSurfaceSnapshot {
    pub(in crate::compositor::tests) alpha_multiplier: u32,
    pub(in crate::compositor::tests) color_conversion: Option<crate::render_backend::yuv::Yuv420Conversion>,
    pub(in crate::compositor::tests) surface_id: u32,
    pub(in crate::compositor::tests) width: u32,
    pub(in crate::compositor::tests) height: u32,
    pub(in crate::compositor::tests) parent_surface_id: Option<u32>,
    pub(in crate::compositor::tests) relationship_id: Option<SubsurfaceRelationshipId>,
    pub(in crate::compositor::tests) local_x: i32,
    pub(in crate::compositor::tests) local_y: i32,
    pub(in crate::compositor::tests) render_x: i32,
    pub(in crate::compositor::tests) render_y: i32,
    pub(in crate::compositor::tests) content_x: i32,
    pub(in crate::compositor::tests) content_y: i32,
    pub(in crate::compositor::tests) origin_x: i32,
    pub(in crate::compositor::tests) origin_y: i32,
    pub(in crate::compositor::tests) active_scene_origin: Option<(i32, i32)>,
    pub(in crate::compositor::tests) active_scene_size: Option<(u32, u32)>,
    /// Stacking index in the active scene, which is what the frame renders.
    pub(in crate::compositor::tests) active_scene_index: Option<usize>,
    pub(in crate::compositor::tests) commit_sequence: u64,
    pub(in crate::compositor::tests) buffer_id: u64,
    pub(in crate::compositor::tests) pixel_checksum: Option<u64>,
    pub(in crate::compositor::tests) buffer_scale: u32,
    pub(in crate::compositor::tests) buffer_transform:
        wayland_server::protocol::wl_output::Transform,
    pub(in crate::compositor::tests) viewport_source: Option<(i64, i64, i64, i64)>,
    pub(in crate::compositor::tests) viewport_destination: Option<(u32, u32)>,
    pub(in crate::compositor::tests) generation: u64,
    pub(in crate::compositor::tests) resize_preview_active: bool,
}

pub(in crate::compositor::tests) struct GeckoGeometryPublicationSnapshot {
    pub(in crate::compositor::tests) expected_geometry: XdgWindowGeometry,
    pub(in crate::compositor::tests) requested_position: (i32, i32),
    pub(in crate::compositor::tests) committed_geometry_before: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) tree_before_parent_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) pointer_motion_count_before_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_enter_count_before_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_leave_count_before_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_focus_before_parent_commit: Option<u32>,
    pub(in crate::compositor::tests) confined_region_update_count_before_parent_commit: usize,
    pub(in crate::compositor::tests) confined_region_updates_before_parent_commit:
        Vec<crate::compositor::input::OutputRegion>,
    pub(in crate::compositor::tests) active_confined_region_before_parent_commit:
        Option<crate::compositor::input::OutputRegion>,
    pub(in crate::compositor::tests) committed_geometry_after: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) tree_after_parent_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) pointer_motion_count_after_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_enter_count_after_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_leave_count_after_parent_commit: usize,
    pub(in crate::compositor::tests) pointer_focus_after_parent_commit: Option<u32>,
    pub(in crate::compositor::tests) confined_region_update_count_after_parent_commit: usize,
    pub(in crate::compositor::tests) confined_region_updates_after_parent_commit:
        Vec<crate::compositor::input::OutputRegion>,
    pub(in crate::compositor::tests) active_confined_region_after_parent_commit:
        Option<crate::compositor::input::OutputRegion>,
    pub(in crate::compositor::tests) logical_frame_origin: Option<(i32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct GeckoModeTransitionGeometryStageSnapshot {
    pub(in crate::compositor::tests) expected_geometry: XdgWindowGeometry,
    pub(in crate::compositor::tests) requested_position: (i32, i32),
    pub(in crate::compositor::tests) committed_geometry: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) root_authority: Option<XdgRootPlacementAuthoritySnapshot>,
    pub(in crate::compositor::tests) tree: Vec<RenderableSurfaceSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct GeckoModeTransitionGeometryEvolutionSnapshot {
    pub(in crate::compositor::tests) fullscreen_committed: bool,
    pub(in crate::compositor::tests) fullscreen_authority:
        Option<XdgRootPlacementAuthoritySnapshot>,
    pub(in crate::compositor::tests) floating_transition_authority:
        Option<XdgRootPlacementAuthoritySnapshot>,
    pub(in crate::compositor::tests) floating_committed: bool,
    pub(in crate::compositor::tests) floating_authority: Option<XdgRootPlacementAuthoritySnapshot>,
    pub(in crate::compositor::tests) stages: Vec<GeckoModeTransitionGeometryStageSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct ToplevelVisualGeometrySnapshot {
    pub(in crate::compositor::tests) local_x: i32,
    pub(in crate::compositor::tests) local_y: i32,
    pub(in crate::compositor::tests) width: u32,
    pub(in crate::compositor::tests) height: u32,
    pub(in crate::compositor::tests) active_resize: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct XdgRootVisualGeometrySnapshot {
    pub(in crate::compositor::tests) placement: SurfacePlacement,
    pub(in crate::compositor::tests) width: u32,
    pub(in crate::compositor::tests) height: u32,
    pub(in crate::compositor::tests) active_resize: bool,
    pub(in crate::compositor::tests) mode_transition: bool,
    pub(in crate::compositor::tests) xdg_configure_serial: Option<u32>,
    pub(in crate::compositor::tests) ack_commit_sequence_floor: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct XdgRootPlacementAuthoritySnapshot {
    pub(in crate::compositor::tests) root_surface_id: u32,
    pub(in crate::compositor::tests) canonical_surface_placement: SurfacePlacement,
    pub(in crate::compositor::tests) logical_window_geometry: Option<WindowGeometry>,
    pub(in crate::compositor::tests) logical_frame_origin: Option<(i32, i32)>,
    pub(in crate::compositor::tests) visual_geometry: Option<XdgRootVisualGeometrySnapshot>,
    pub(in crate::compositor::tests) committed_window_geometry: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) renderable_placement: SurfacePlacement,
    pub(in crate::compositor::tests) render_placement: Option<SurfacePlacement>,
    pub(in crate::compositor::tests) resolved_render_origin: (i32, i32),
    pub(in crate::compositor::tests) active_scene_origin: Option<(i32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct CsdResizeRegressionSnapshot {
    pub(in crate::compositor::tests) toplevel_width: i32,
    pub(in crate::compositor::tests) toplevel_height: i32,
    pub(in crate::compositor::tests) toplevel_configure_count: usize,
    pub(in crate::compositor::tests) surfaces: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) visual: Option<ToplevelVisualGeometrySnapshot>,
    pub(in crate::compositor::tests) window_geometry: Option<XdgWindowGeometry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct CsdConsecutiveResizeSnapshots {
    pub(in crate::compositor::tests) first_final: CsdResizeRegressionSnapshot,
    pub(in crate::compositor::tests) second_preview: CsdResizeRegressionSnapshot,
    pub(in crate::compositor::tests) second_final: CsdResizeRegressionSnapshot,
    pub(in crate::compositor::tests) third_preview: CsdResizeRegressionSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::compositor::tests) struct CsdTopLeftResizeSnapshot {
    pub(in crate::compositor::tests) first_final: CsdResizeRegressionSnapshot,
    pub(in crate::compositor::tests) top_left_preview: CsdResizeRegressionSnapshot,
}

pub(in crate::compositor::tests) struct WindowGeometryCommitSnapshots {
    pub(in crate::compositor::tests) before_pending: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) before_pending_geometry: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) after_pending_without_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_pending_without_commit_geometry:
        Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) after_geometry_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_geometry_commit_geometry: Option<XdgWindowGeometry>,
}

pub(in crate::compositor::tests) struct ExplicitSyncWindowGeometrySnapshots {
    pub(in crate::compositor::tests) before_blocked_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) before_blocked_geometry: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) while_acquire_blocked: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) blocked_geometry: Option<XdgWindowGeometry>,
    pub(in crate::compositor::tests) after_acquire_ready: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_acquire_geometry: Option<XdgWindowGeometry>,
}

pub(in crate::compositor::tests) struct SynchronizedCommitSnapshots {
    pub(in crate::compositor::tests) before_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) before_child_generation: u64,
    pub(in crate::compositor::tests) after_child_generation: u64,
    pub(in crate::compositor::tests) after_parent_generation: u64,
}

pub(in crate::compositor::tests) struct RootBeforeChildSnapshots {
    pub(in crate::compositor::tests) after_root: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_child_without_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_next_parent: Vec<RenderableSurfaceSnapshot>,
}

pub(in crate::compositor::tests) struct GeckoPreRoleAdoptionSnapshots {
    pub(in crate::compositor::tests) after_roleless_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_relationship: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) before_parent_commit: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_adoption: Vec<RenderableSurfaceSnapshot>,
}

pub(in crate::compositor::tests) struct DesynchronizedSubsurfaceSnapshots {
    pub(in crate::compositor::tests) before_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_latest_child: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent: Vec<RenderableSurfaceSnapshot>,
}

pub(in crate::compositor::tests) struct MultipleSynchronizedCommitSnapshots {
    pub(in crate::compositor::tests) before_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) after_parent: Vec<RenderableSurfaceSnapshot>,
    pub(in crate::compositor::tests) superseded_buffer_releases: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::compositor::tests) struct ClientCursorSnapshot {
    pub(in crate::compositor::tests) surface_id: u32,
    pub(in crate::compositor::tests) buffer_id: u64,
    pub(in crate::compositor::tests) commit_sequence: u64,
    pub(in crate::compositor::tests) first_pixel: Option<u32>,
    pub(in crate::compositor::tests) journal_contains_commit_sequence: bool,
    pub(in crate::compositor::tests) logical_x: i32,
    pub(in crate::compositor::tests) logical_y: i32,
    pub(in crate::compositor::tests) width: u32,
    pub(in crate::compositor::tests) height: u32,
    pub(in crate::compositor::tests) buffer_scale: u32,
    pub(in crate::compositor::tests) buffer_transform:
        wayland_server::protocol::wl_output::Transform,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::compositor::tests) struct InteractionCursorStateSnapshot {
    pub(in crate::compositor::tests) override_active: bool,
    pub(in crate::compositor::tests) visible: bool,
    pub(in crate::compositor::tests) pointer_x: f64,
    pub(in crate::compositor::tests) pointer_y: f64,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct WindowInteractionCursorSnapshots {
    pub(in crate::compositor::tests) before_cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) during_cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) after_cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) before_state: InteractionCursorStateSnapshot,
    pub(in crate::compositor::tests) during_state: InteractionCursorStateSnapshot,
    pub(in crate::compositor::tests) after_state: InteractionCursorStateSnapshot,
    pub(in crate::compositor::tests) pointer_motion_count_before: usize,
    pub(in crate::compositor::tests) pointer_motion_count_during: usize,
    pub(in crate::compositor::tests) pointer_motion_count_after: usize,
    pub(in crate::compositor::tests) relative_motion_count_before: usize,
    pub(in crate::compositor::tests) relative_motion_count_during: usize,
    pub(in crate::compositor::tests) relative_motion_count_after: usize,
    pub(in crate::compositor::tests) resize_geometry_during: Option<ToplevelVisualGeometrySnapshot>,
    pub(in crate::compositor::tests) moved_root_origin_during: Option<(i32, i32)>,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct CursorSurfaceCommitSnapshot {
    pub(in crate::compositor::tests) renderable_count: usize,
    pub(in crate::compositor::tests) cursor_before_commit: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) pre_role_current_buffer:
        Option<SurfaceBufferOwnershipSnapshot>,
    pub(in crate::compositor::tests) current_buffer_after_set_cursor:
        Option<SurfaceBufferOwnershipSnapshot>,
    pub(in crate::compositor::tests) generation_before_set_cursor: Option<u64>,
    pub(in crate::compositor::tests) generation_after_set_cursor: Option<u64>,
    pub(in crate::compositor::tests) cursor_after_null_buffer_cleared: Option<bool>,
    pub(in crate::compositor::tests) callback_state: Option<(bool, bool)>,
    pub(in crate::compositor::tests) cause: RenderGenerationCause,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct CursorTransitionSnapshots {
    pub(in crate::compositor::tests) initial: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) hotspot_changed: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) hidden: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) reselected: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) replaced: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) destroyed: Option<ClientCursorSnapshot>,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct CompositorOnlyCursorMotionSnapshot {
    pub(in crate::compositor::tests) cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) visual_changed: bool,
    pub(in crate::compositor::tests) render_generation_before: u64,
    pub(in crate::compositor::tests) render_generation_after: u64,
    pub(in crate::compositor::tests) scene_generation_before: u64,
    pub(in crate::compositor::tests) scene_generation_after: u64,
    pub(in crate::compositor::tests) cause: RenderGenerationCause,
    pub(in crate::compositor::tests) pointer_event_log_before: Vec<&'static str>,
    pub(in crate::compositor::tests) pointer_event_log_after: Vec<&'static str>,
    pub(in crate::compositor::tests) relative_motion_count_before: usize,
    pub(in crate::compositor::tests) relative_motion_count_after: usize,
    pub(in crate::compositor::tests) pointer_focus_surface_before: Option<u32>,
    pub(in crate::compositor::tests) pointer_focus_surface_after: Option<u32>,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct CursorMotionStateSnapshot {
    pub(in crate::compositor::tests) cursor: Option<ClientCursorSnapshot>,
    pub(in crate::compositor::tests) visual_changed: bool,
    pub(in crate::compositor::tests) render_generation: u64,
    pub(in crate::compositor::tests) scene_generation: u64,
    pub(in crate::compositor::tests) cause: RenderGenerationCause,
    pub(in crate::compositor::tests) pointer_event_log: Vec<&'static str>,
    pub(in crate::compositor::tests) pointer_motion_count: usize,
    pub(in crate::compositor::tests) relative_motion_count: usize,
    pub(in crate::compositor::tests) pointer_focus_surface: Option<u32>,
}

#[derive(Debug)]
pub(in crate::compositor::tests) struct CompositorOnlyCursorSynchronizationSnapshots {
    pub(in crate::compositor::tests) initial: CursorMotionStateSnapshot,
    pub(in crate::compositor::tests) compositor_only: CursorMotionStateSnapshot,
    pub(in crate::compositor::tests) interaction: CursorMotionStateSnapshot,
    pub(in crate::compositor::tests) normal_motion: CursorMotionStateSnapshot,
    pub(in crate::compositor::tests) interaction_update_applied: bool,
    pub(in crate::compositor::tests) resize_visual_active: bool,
}

impl RegistryTestState {
    pub(in crate::compositor::tests) fn toplevel_has_state(
        &self,
        expected: client_xdg_toplevel::State,
    ) -> bool {
        let expected = (expected as u32).to_ne_bytes();
        self.toplevel_states
            .chunks_exact(4)
            .any(|state| state == expected)
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &wl_registry::WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_compositor::WlCompositor, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_compositor::WlCompositor,
        _event: client_wl_compositor::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_xwayland_shell_v1::XwaylandShellV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_xwayland_shell_v1::XwaylandShellV1,
        _event: client_xwayland_shell_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_xwayland_surface_v1::XwaylandSurfaceV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_xwayland_surface_v1::XwaylandSurfaceV1,
        _event: client_xwayland_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_astrea_shortcuts_manager_v1::AstreaShortcutsManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_astrea_shortcuts_manager_v1::AstreaShortcutsManagerV1,
        _event: client_astrea_shortcuts_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_astrea_shortcut_v1::AstreaShortcutV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_astrea_shortcut_v1::AstreaShortcutV1,
        event: client_astrea_shortcut_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_astrea_shortcut_v1::Event::Pressed { serial, timestamp } => {
                state.astrea_shortcut_pressed_count += 1;
                state.astrea_shortcut_pressed_serials.push(serial);
                state.astrea_shortcut_pressed_timestamps.push(timestamp);
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Pressed { serial, timestamp });
            }
            client_astrea_shortcut_v1::Event::Cancelled { serial } => {
                state.astrea_shortcut_cancelled_count += 1;
                state.astrea_shortcut_cancelled_serials.push(serial);
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Cancelled { serial });
            }
            client_astrea_shortcut_v1::Event::Rejected { serial, reason } => {
                state.astrea_shortcut_rejected.push((serial, reason));
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Rejected { serial, reason });
            }
            client_astrea_shortcut_v1::Event::Registered { serial } => {
                state.astrea_shortcut_registered_serials.push(serial);
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Registered { serial });
            }
            client_astrea_shortcut_v1::Event::Repeated { serial, timestamp } => {
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Repeated { serial, timestamp });
            }
            client_astrea_shortcut_v1::Event::Released { serial, timestamp } => {
                state
                    .astrea_shortcut_events
                    .push(AstreaShortcutEventRecord::Released { serial, timestamp });
            }
        }
    }
}

impl Dispatch<client_wl_surface::WlSurface, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_wl_surface::WlSurface,
        event: client_wl_surface::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_surface::Event::Enter { output } => {
                state.surface_enter_count += 1;
                state
                    .surface_enter_surface_ids
                    .push(proxy.id().protocol_id());
                state
                    .surface_enter_output_ids
                    .push(output.id().protocol_id());
                state.surface_event_log.push("enter");
            }
            client_wl_surface::Event::Leave { output } => {
                state.surface_leave_count += 1;
                state
                    .surface_leave_surface_ids
                    .push(proxy.id().protocol_id());
                state
                    .surface_leave_output_ids
                    .push(output.id().protocol_id());
                state.surface_event_log.push("leave");
            }
            client_wl_surface::Event::PreferredBufferScale { factor } => {
                state.preferred_buffer_scales.push(factor);
                state.surface_event_log.push("preferred_scale");
            }
            client_wl_surface::Event::PreferredBufferTransform { transform } => {
                let transform = match transform {
                    WEnum::Value(transform) => transform,
                    WEnum::Unknown(_) => return,
                };
                state.preferred_buffer_transforms.push(transform);
                state.surface_event_log.push("preferred_transform");
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wl_subcompositor::WlSubcompositor, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_subcompositor::WlSubcompositor,
        _event: client_wl_subcompositor::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_subsurface::WlSubsurface, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_subsurface::WlSubsurface,
        _event: client_wl_subsurface::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_region::WlRegion, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_region::WlRegion,
        _event: client_wl_region::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_data_device_manager::WlDataDeviceManager, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_data_device_manager::WlDataDeviceManager,
        _event: client_wl_data_device_manager::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_data_device::WlDataDevice, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_wl_data_device::WlDataDevice,
        event: client_wl_data_device::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_data_device::Event::DataOffer { .. } => {
                state.event_timeline.push(TestWaylandEvent::DataOffer);
            }
            client_wl_data_device::Event::Enter {
                serial,
                surface,
                x,
                y,
                id,
            } => {
                state.data_device_enter_count += 1;
                state.data_device_enter_serial = Some(serial);
                state.data_device_enter_surface_id = Some(surface.id().protocol_id());
                state.data_device_enter_x = Some(x);
                state.data_device_enter_y = Some(y);
                state.data_device_drag_offer = id;
                state
                    .event_timeline
                    .push(TestWaylandEvent::DataDeviceEnter {
                        surface_id: surface.id().protocol_id(),
                    });
            }
            client_wl_data_device::Event::Leave => {
                state.data_device_leave_count += 1;
                state.event_timeline.push(TestWaylandEvent::DataDeviceLeave);
            }
            client_wl_data_device::Event::Motion { .. } => {
                state.data_device_motion_count += 1;
                state
                    .event_timeline
                    .push(TestWaylandEvent::DataDeviceMotion);
            }
            client_wl_data_device::Event::Drop => {
                state.data_device_drop_count += 1;
                state.event_timeline.push(TestWaylandEvent::DataDeviceDrop);
            }
            client_wl_data_device::Event::Selection { id } => {
                state.data_device_selection_events.push(id.is_some());
                state
                    .data_device_selection_offers
                    .push((proxy.id().protocol_id(), id.clone()));
                state.data_device_selection_offer = id;
                state
                    .event_timeline
                    .push(if state.data_device_selection_offer.is_some() {
                        TestWaylandEvent::SelectionSome
                    } else {
                        TestWaylandEvent::SelectionNone
                    });
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        RegistryTestState,
        client_wl_data_device::WlDataDevice,
        [0 => (client_wl_data_offer::WlDataOffer, ())]
    );
}

impl Dispatch<client_wl_data_offer::WlDataOffer, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_data_offer::WlDataOffer,
        event: client_wl_data_offer::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_data_offer::Event::Offer { mime_type } => {
                state.data_offer_mime_types.push(mime_type.clone());
                state
                    .event_timeline
                    .push(TestWaylandEvent::DataOfferMime(mime_type));
            }
            client_wl_data_offer::Event::SourceActions { source_actions } => {
                let actions = match source_actions {
                    WEnum::Value(actions) => actions.bits(),
                    WEnum::Unknown(actions) => actions,
                };
                state.data_offer_source_actions.push(actions);
            }
            client_wl_data_offer::Event::Action { dnd_action } => {
                let action = match dnd_action {
                    WEnum::Value(action) => action.bits(),
                    WEnum::Unknown(action) => action,
                };
                state.data_offer_actions.push(action);
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wl_touch::WlTouch, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_touch::WlTouch,
        _event: client_wl_touch::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_data_source::WlDataSource, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_data_source::WlDataSource,
        event: client_wl_data_source::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_data_source::Event::Send { mime_type, fd } => {
                state.data_source_send_mime_types.push(mime_type);
                let mut file = File::from(fd);
                let _ = file.write_all(
                    state
                        .clipboard_payload
                        .as_deref()
                        .unwrap_or(b"clipboard payload"),
                );
            }
            client_wl_data_source::Event::Cancelled => {
                state.data_source_cancelled_count += 1;
                state.data_source_cancelled = true;
            }
            client_wl_data_source::Event::Target { mime_type } => {
                state.data_source_target_mime_types.push(mime_type);
            }
            client_wl_data_source::Event::Action { dnd_action } => {
                let action = match dnd_action {
                    WEnum::Value(action) => action.bits(),
                    WEnum::Unknown(action) => action,
                };
                state.data_source_actions.push(action);
            }
            client_wl_data_source::Event::DndDropPerformed => {
                state.data_source_dnd_drop_performed_count += 1;
            }
            client_wl_data_source::Event::DndFinished => {
                state.data_source_dnd_finished_count += 1;
            }
            _ => {}
        }
    }
}

impl
    Dispatch<client_zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
        _event: client_zwp_primary_selection_device_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        proxy: &client_zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        event: client_zwp_primary_selection_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_primary_selection_device_v1::Event::DataOffer { offer } => {
                state.primary_selection_offer = Some(offer);
            }
            client_zwp_primary_selection_device_v1::Event::Selection { id } => {
                state.primary_selection_events.push(id.is_some());
                state
                    .primary_selection_offers
                    .push((proxy.id().protocol_id(), id.clone()));
                state.primary_selection_offer = id;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        RegistryTestState,
        client_zwp_primary_selection_device_v1::ZwpPrimarySelectionDeviceV1,
        [0 => (client_zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ())]
    );
}

impl Dispatch<client_zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1,
        event: client_zwp_primary_selection_offer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_zwp_primary_selection_offer_v1::Event::Offer { mime_type } = event {
            state.primary_offer_mime_types.push(mime_type);
        }
    }
}

impl Dispatch<client_zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_primary_selection_source_v1::ZwpPrimarySelectionSourceV1,
        event: client_zwp_primary_selection_source_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_primary_selection_source_v1::Event::Send { mime_type, fd } => {
                state.primary_source_send_mime_types.push(mime_type);
                let mut file = File::from(fd);
                let _ = file.write_all(b"primary payload");
            }
            client_zwp_primary_selection_source_v1::Event::Cancelled => {
                state.primary_source_cancelled_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_ext_data_control_manager_v1::ExtDataControlManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_ext_data_control_manager_v1::ExtDataControlManagerV1,
        _event: client_ext_data_control_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_ext_data_control_device_v1::ExtDataControlDeviceV1,
        event: client_ext_data_control_device_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_ext_data_control_device_v1::Event::DataOffer { id: _ } => {}
            client_ext_data_control_device_v1::Event::Selection { id } => {
                state.data_control_selection_events.push(id.is_some());
                state
                    .data_control_clipboard_offers
                    .push((proxy.id().protocol_id(), id.clone()));
                state.data_control_clipboard_offer = id;
            }
            client_ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state
                    .data_control_primary_selection_events
                    .push(id.is_some());
                state
                    .data_control_primary_offers
                    .push((proxy.id().protocol_id(), id.clone()));
                state.data_control_primary_offer = id;
            }
            client_ext_data_control_device_v1::Event::Finished => {}
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        RegistryTestState,
        client_ext_data_control_device_v1::ExtDataControlDeviceV1,
        [0 => (client_ext_data_control_offer_v1::ExtDataControlOfferV1, ())]
    );
}

impl Dispatch<client_ext_data_control_offer_v1::ExtDataControlOfferV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_ext_data_control_offer_v1::ExtDataControlOfferV1,
        event: client_ext_data_control_offer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.data_control_offer_mime_types.push(mime_type);
        }
    }
}

impl Dispatch<client_ext_data_control_source_v1::ExtDataControlSourceV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_ext_data_control_source_v1::ExtDataControlSourceV1,
        event: client_ext_data_control_source_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                state.data_control_source_send_mime_types.push(mime_type);
                let mut file = File::from(fd);
                let _ = file.write_all(b"data-control payload");
            }
            client_ext_data_control_source_v1::Event::Cancelled => {
                state.data_control_source_cancelled_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wl_callback::WlCallback, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_wl_callback::WlCallback,
        event: client_wl_callback::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_wl_callback::Event::Done { callback_data } = event {
            state.frame_done = true;
            state.frame_done_time = Some(callback_data);
            state.frame_done_callbacks.push(proxy.id().protocol_id());
            if state.tracked_frame_callback_id == Some(proxy.id().protocol_id()) {
                state.frame_completion_event_log.push("frame_callback");
            }
        }
    }
}

impl Dispatch<client_wl_output::WlOutput, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_output::WlOutput,
        event: client_wl_output::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_output::Event::Geometry {
                physical_width,
                physical_height,
                ..
            } => {
                state.output_physical_size = (physical_width, physical_height);
            }
            client_wl_output::Event::Done => {
                state.output_done = true;
                state.output_event_log.push("wl_output.done");
            }
            client_wl_output::Event::Mode {
                width,
                height,
                refresh,
                ..
            } => {
                state.output_mode_count += 1;
                state.output_width = width;
                state.output_height = height;
                state.output_refresh_millihertz = refresh;
            }
            client_wl_output::Event::Scale { .. } => {
                state.output_scale_count += 1;
            }
            client_wl_output::Event::Name { .. } => {
                state.output_name = true;
            }
            client_wl_output::Event::Description { .. } => {
                state.output_description = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_zxdg_output_manager_v1::ZxdgOutputManagerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_zxdg_output_manager_v1::ZxdgOutputManagerV1,
        _event: client_zxdg_output_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zxdg_output_v1::ZxdgOutputV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zxdg_output_v1::ZxdgOutputV1,
        event: client_zxdg_output_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zxdg_output_v1::Event::LogicalPosition { x, y } => {
                state.output_event_log.push("logical_position");
                state.xdg_logical_position = Some((x, y));
            }
            client_zxdg_output_v1::Event::LogicalSize { width, height } => {
                state.output_event_log.push("logical_size");
                state.xdg_logical_size = Some((width, height));
            }
            client_zxdg_output_v1::Event::Name { name } => {
                state.output_event_log.push("xdg_name");
                state.xdg_name = Some(name);
            }
            client_zxdg_output_v1::Event::Description { description } => {
                state.output_event_log.push("xdg_description");
                state.xdg_description = Some(description);
            }
            client_zxdg_output_v1::Event::Done => {
                state.output_event_log.push("xdg_done");
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wl_seat::WlSeat, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_seat::WlSeat,
        event: client_wl_seat::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            state.seat_has_pointer = capabilities.contains(client_wl_seat::Capability::Pointer);
            state.seat_has_keyboard = capabilities.contains(client_wl_seat::Capability::Keyboard);
        } else if let client_wl_seat::Event::Name { .. } = event {
            state.seat_name = true;
        }
    }
}

impl Dispatch<client_wl_keyboard::WlKeyboard, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_keyboard::WlKeyboard,
        event: client_wl_keyboard::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                let surface_id = surface.id().protocol_id();
                state.keyboard_enter_serial = Some(serial);
                state.keyboard_enter_surface_id = Some(surface_id);
                state.keyboard_enter_count += 1;
                state.keyboard_event_log.push("keyboard_enter");
                state
                    .event_timeline
                    .push(TestWaylandEvent::KeyboardEnter { surface_id });
            }
            client_wl_keyboard::Event::Leave { surface, .. } => {
                state.keyboard_leave_count += 1;
                state.keyboard_event_log.push("keyboard_leave");
                state.event_timeline.push(TestWaylandEvent::KeyboardLeave {
                    surface_id: surface.id().protocol_id(),
                });
            }
            client_wl_keyboard::Event::Keymap { fd, size, .. } => {
                state.keyboard_keymap = true;
                state.keyboard_event_log.push("keyboard_keymap");
                state.keyboard_keymap_size = size;
                let mut bytes = vec![0; size as usize];
                let mut file = File::from(fd);
                let _ = file.read_exact(&mut bytes);
                state.keyboard_keymap_bytes = bytes;
            }
            client_wl_keyboard::Event::Key { serial, key, .. } => {
                state.keyboard_key = true;
                state.keyboard_key_serial = Some(serial);
                state.keyboard_keys.push(key);
                state.keyboard_event_log.push("keyboard_key");
            }
            client_wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.keyboard_mods_depressed.push(mods_depressed);
                state.keyboard_mods_latched.push(mods_latched);
                state.keyboard_mods_locked.push(mods_locked);
                state.keyboard_groups.push(group);
                state.keyboard_event_log.push("keyboard_modifiers");
                state
                    .event_timeline
                    .push(TestWaylandEvent::KeyboardModifiers);
            }
            client_wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.keyboard_repeat_info = true;
                state.keyboard_repeat_rates.push(rate);
                state.keyboard_repeat_delays.push(delay);
                state.keyboard_event_log.push("keyboard_repeat_info");
            }
            _ => {}
        }
    }
}

impl
    Dispatch<
        client_zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        (),
    > for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        _event: client_zwp_keyboard_shortcuts_inhibit_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }

    wayland_client::event_created_child!(
        RegistryTestState,
        client_zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
        [0 => (client_zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ())]
    );
}

impl Dispatch<client_zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
        event: client_zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                state.shortcut_inhibitor_active_count += 1;
            }
            client_zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                state.shortcut_inhibitor_inactive_count += 1;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
        _event: client_zwp_relative_pointer_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: client_zwp_relative_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = event
        {
            state.relative_motion_count += 1;
            state
                .relative_motion_resource_ids
                .push(_proxy.id().protocol_id());
            state.relative_motion_utime = Some((u64::from(utime_hi) << 32) | u64::from(utime_lo));
            state.relative_motion_dx = Some(dx);
            state.relative_motion_dy = Some(dy);
            state.relative_motion_dx_unaccel = Some(dx_unaccel);
            state.relative_motion_dy_unaccel = Some(dy_unaccel);
            state.sdl_pending_relative_motion_count += 1;
            state.pointer_event_log.push("relative");
            state.event_timeline.push(TestWaylandEvent::RelativeMotion);
        }
    }
}

impl Dispatch<client_zwp_pointer_constraints_v1::ZwpPointerConstraintsV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
        _event: client_zwp_pointer_constraints_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: client_zwp_locked_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_locked_pointer_v1::Event::Locked => {
                state.locked_count += 1;
                state.pointer_event_log.push("locked");
            }
            client_zwp_locked_pointer_v1::Event::Unlocked => {
                state.unlocked_count += 1;
                state.pointer_event_log.push("unlocked");
            }
            _ => {}
        }
    }
}

impl Dispatch<client_zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: client_zwp_confined_pointer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_confined_pointer_v1::Event::Confined => state.confined_count += 1,
            client_zwp_confined_pointer_v1::Event::Unconfined => state.unconfined_count += 1,
            _ => {}
        }
    }
}

impl Dispatch<client_wp_pointer_warp_v1::WpPointerWarpV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_pointer_warp_v1::WpPointerWarpV1,
        _event: client_wp_pointer_warp_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        _event: client_zwp_idle_inhibit_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
        _event: client_zwp_idle_inhibitor_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_shm::WlShm, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_shm::WlShm,
        _event: client_wl_shm::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_shm_pool::WlShmPool, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wl_shm_pool::WlShmPool,
        _event: client_wl_shm_pool::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wl_buffer::WlBuffer, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_wl_buffer::WlBuffer,
        event: client_wl_buffer::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_wl_buffer::Event::Release = event {
            state.buffer_release_count += 1;
            state.buffer_release_ids.push(proxy.id().protocol_id());
            state.frame_completion_event_log.push("buffer_release");
        }
    }
}

impl Dispatch<client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
        event: client_zwp_linux_dmabuf_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                let modifier = ((modifier_hi as u64) << 32) | u64::from(modifier_lo);
                state.dmabuf_modifier |=
                    format == DRM_FORMAT_ARGB8888 && modifier == DRM_FORMAT_MOD_LINEAR;
            }
            client_zwp_linux_dmabuf_v1::Event::Format { format } => {
                state.dmabuf_modifier |= format == DRM_FORMAT_ARGB8888;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        event: client_zwp_linux_buffer_params_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_linux_buffer_params_v1::Event::Failed => {
                state.dmabuf_failed = true;
            }
            client_zwp_linux_buffer_params_v1::Event::Created { .. } => {
                state.dmabuf_created = true;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(
        RegistryTestState,
        client_zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
        [
            0 => (client_wl_buffer::WlBuffer, ())
        ]
    );
}

impl Dispatch<client_wl_drm::WlDrm, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wl_drm::WlDrm,
        event: client_wl_drm::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wl_drm::Event::Device { name } => {
                state.wl_drm_device |= name.starts_with("/dev/dri/");
            }
            client_wl_drm::Event::Capabilities { value } => {
                state.wl_drm_capabilities |= value & 1 == 1;
            }
            client_wl_drm::Event::Format { format } => {
                state.wl_drm_format |= format == DRM_FORMAT_ARGB8888;
            }
            client_wl_drm::Event::Authenticated => {
                state.wl_drm_authenticated = true;
            }
        }
    }
}

impl Dispatch<client_zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1,
        event: client_zwp_linux_dmabuf_feedback_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                state.dmabuf_feedback_main_device |= !device.is_empty();
            }
            client_zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd: _, size } => {
                state.dmabuf_feedback_format_table |= size >= 16;
                state.dmabuf_feedback_format_table_size = size;
            }
            client_zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                state.dmabuf_feedback_tranche_formats |= indices.len() >= 2;
                state.dmabuf_feedback_tranche_indices.push(indices);
            }
            client_zwp_linux_dmabuf_feedback_v1::Event::TrancheTargetDevice { device } => {
                state.dmabuf_feedback_tranche_targets.push(device);
            }
            client_zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags { flags } => {
                state.dmabuf_feedback_tranche_scanout.push(matches!(
                    flags,
                    WEnum::Value(value)
                        if value.contains(
                            client_zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout,
                        )
                ));
                state.dmabuf_feedback_tranche_sampling.push(matches!(
                    flags,
                    WEnum::Value(value)
                        if value.contains(
                            client_zwp_linux_dmabuf_feedback_v1::TrancheFlags::Sampling,
                        )
                ));
            }
            client_zwp_linux_dmabuf_feedback_v1::Event::Done => {
                state.dmabuf_feedback_done = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
        _event: client_wp_linux_drm_syncobj_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
        _event: client_wp_linux_drm_syncobj_timeline_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
        _event: client_wp_linux_drm_syncobj_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_presentation::WpPresentation, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wp_presentation::WpPresentation,
        event: client_wp_presentation::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_wp_presentation::Event::ClockId { clk_id } = event {
            state.presentation_clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<client_wp_presentation_feedback::WpPresentationFeedback, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wp_presentation_feedback::WpPresentationFeedback,
        event: client_wp_presentation_feedback::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                seq_hi,
                seq_lo,
                flags,
                ..
            } => {
                state.presentation_presented_count += 1;
                state
                    .presentation_feedback_event_log
                    .push((_proxy.id().protocol_id(), "presented"));
                state.presentation_timestamp = Some((tv_sec_hi, tv_sec_lo, tv_nsec));
                state.presentation_sequence = Some((seq_hi, seq_lo));
                if let WEnum::Value(flags) = flags {
                    state.presentation_kind = Some(flags);
                }
            }
            client_wp_presentation_feedback::Event::Discarded => {
                state.presentation_discarded_count += 1;
                state
                    .presentation_feedback_event_log
                    .push((_proxy.id().protocol_id(), "discarded"));
            }
            _ => {}
        }
    }
}

impl Dispatch<client_wp_viewporter::WpViewporter, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_viewporter::WpViewporter,
        _event: client_wp_viewporter::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_viewport::WpViewport, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_viewport::WpViewport,
        _event: client_wp_viewport::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _event: client_wp_fractional_scale_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_fractional_scale_v1::WpFractionalScaleV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_wp_fractional_scale_v1::WpFractionalScaleV1,
        event: client_wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            state.fractional_preferred_scales.push(scale);
        }
    }
}

impl Dispatch<client_xdg_wm_base::XdgWmBase, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        proxy: &client_xdg_wm_base::XdgWmBase,
        event: client_xdg_wm_base::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}

impl Dispatch<client_xdg_activation_v1::XdgActivationV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_xdg_activation_v1::XdgActivationV1,
        _event: client_xdg_activation_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_xdg_activation_token_v1::XdgActivationTokenV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_xdg_activation_token_v1::XdgActivationTokenV1,
        event: client_xdg_activation_token_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_xdg_activation_token_v1::Event::Done { token } = event {
            state.activation_token_done = Some(token);
        }
    }
}

impl Dispatch<client_zwlr_layer_shell_v1::ZwlrLayerShellV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_zwlr_layer_shell_v1::ZwlrLayerShellV1,
        _event: client_zwlr_layer_shell_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: client_zwlr_layer_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                state.layer_surface_configured = true;
                state.layer_surface_configure_count += 1;
                state.layer_surface_configure_serials.push(serial);
                state.layer_surface_configures.push((serial, width, height));
                state.layer_surface_width = width;
                state.layer_surface_height = height;
                if !state.suppress_layer_surface_ack {
                    proxy.ack_configure(serial);
                }
            }
            client_zwlr_layer_surface_v1::Event::Closed => {
                state.layer_surface_closed = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_xdg_surface::XdgSurface, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        proxy: &client_xdg_surface::XdgSurface,
        event: client_xdg_surface::Event,
        _data: &(),
        conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_xdg_surface::Event::Configure { serial } = event {
            state.surface_configured = true;
            state.surface_configure_count += 1;
            state.surface_configure_serials.push(serial);
            state.toplevel_event_log.push("xdg_surface_configure");
            if !state.suppress_xdg_surface_ack {
                proxy.ack_configure(serial);
            }
            if !state.suppress_xdg_surface_commit {
                commit_registered_initial_xdg_test_buffer(proxy);
            }
            let _ = conn.roundtrip();
        }
    }
}

impl Dispatch<client_xdg_toplevel::XdgToplevel, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_xdg_toplevel::XdgToplevel,
        event: client_xdg_toplevel::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_xdg_toplevel::Event::WmCapabilities { capabilities } => {
                state.toplevel_wm_capabilities_count += 1;
                state.toplevel_wm_capabilities = capabilities
                    .chunks_exact(4)
                    .map(|bytes| u32::from_ne_bytes(bytes.try_into().unwrap()))
                    .collect();
                state.toplevel_event_log.push("wm_capabilities");
            }
            client_xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                state.toplevel_configured = true;
                state.toplevel_configure_count += 1;
                state.toplevel_width = width;
                state.toplevel_height = height;
                state.toplevel_states = states;
                state.toplevel_event_log.push("toplevel_configure");
            }
            _ => {}
        }
    }
}

impl Dispatch<client_xdg_positioner::XdgPositioner, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_xdg_positioner::XdgPositioner,
        _event: client_xdg_positioner::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_xdg_popup::XdgPopup, ()> for RegistryTestState {
    fn event(
        state: &mut Self,
        _proxy: &client_xdg_popup::XdgPopup,
        event: client_xdg_popup::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        match event {
            client_xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                state.popup_configured = true;
                state.popup_configure_count += 1;
                state.popup_x = x;
                state.popup_y = y;
                state.popup_width = width;
                state.popup_height = height;
            }
            client_xdg_popup::Event::Repositioned { token } => {
                state.popup_repositioned_token = Some(token);
            }
            client_xdg_popup::Event::PopupDone => {
                state.popup_done = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<client_zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        _event: client_zxdg_decoration_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
        event: client_zxdg_toplevel_decoration_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            let mode = match mode {
                WEnum::Value(client_zxdg_toplevel_decoration_v1::Mode::ClientSide) => 1,
                WEnum::Value(client_zxdg_toplevel_decoration_v1::Mode::ServerSide) => 2,
                WEnum::Value(_) => 0,
                WEnum::Unknown(mode) => mode,
            };
            state.decoration_configure_count += 1;
            state.decoration_configure_modes.push(mode);
            state.toplevel_event_log.push("decoration_configure");
        }
    }
}

impl Dispatch<client_wp_fifo_manager_v1::WpFifoManagerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_fifo_manager_v1::WpFifoManagerV1,
        _event: client_wp_fifo_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_fifo_v1::WpFifoV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_fifo_v1::WpFifoV1,
        _event: client_wp_fifo_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_commit_timing_manager_v1::WpCommitTimingManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
        _event: client_wp_commit_timing_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_commit_timer_v1::WpCommitTimerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_commit_timer_v1::WpCommitTimerV1,
        _event: client_wp_commit_timer_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_tearing_control_manager_v1::WpTearingControlManagerV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_tearing_control_manager_v1::WpTearingControlManagerV1,
        _event: client_wp_tearing_control_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_tearing_control_v1::WpTearingControlV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_tearing_control_v1::WpTearingControlV1,
        _event: client_wp_tearing_control_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_content_type_manager_v1::WpContentTypeManagerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_content_type_manager_v1::WpContentTypeManagerV1,
        _event: client_wp_content_type_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1, ()>
    for RegistryTestState
{
    fn event(
        state: &mut Self,
        _proxy: &client_ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
        event: client_ext_background_effect_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
        if let client_ext_background_effect_manager_v1::Event::Capabilities {
            flags: WEnum::Value(flags),
        } = event
        {
            state.background_effect_capabilities.push(flags.bits());
        }
    }
}

impl Dispatch<client_ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1, ()>
    for RegistryTestState
{
    fn event(
        _state: &mut Self,
        _proxy: &client_ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
        _event: client_ext_background_effect_surface_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_astrea_effects_manager_v1::AstreaEffectsManagerV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_astrea_effects_manager_v1::AstreaEffectsManagerV1,
        _event: client_astrea_effects_manager_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_astrea_surface_effect_v1::AstreaSurfaceEffectV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_astrea_surface_effect_v1::AstreaSurfaceEffectV1,
        _event: client_astrea_surface_effect_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<client_wp_content_type_v1::WpContentTypeV1, ()> for RegistryTestState {
    fn event(
        _state: &mut Self,
        _proxy: &client_wp_content_type_v1::WpContentTypeV1,
        _event: client_wp_content_type_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qhandle: &QueueHandle<Self>,
    ) {
    }
}
