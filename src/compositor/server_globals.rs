use super::*;
use crate::astrea_background_effect_coverage::server::astrea_background_effect_coverage_manager_v1;
use crate::astrea_effects::server::astrea_effects_manager_v1;
use crate::astrea_screen_capture::server::astrea_screen_capture_manager_v1;
use crate::astrea_shell_auth::server::astrea_shell_auth_manager_v1;
use wayland_protocols::ext::background_effect::v1::server::ext_background_effect_manager_v1;
use wayland_protocols::ext::workspace::v1::server::ext_workspace_manager_v1;
use wayland_protocols::wp::{
    commit_timing::v1::server::wp_commit_timing_manager_v1,
    content_type::v1::server::wp_content_type_manager_v1,
    cursor_shape::v1::server::wp_cursor_shape_manager_v1, fifo::v1::server::wp_fifo_manager_v1,
    keyboard_shortcuts_inhibit::zv1::server::zwp_keyboard_shortcuts_inhibit_manager_v1,
    tearing_control::v1::server::wp_tearing_control_manager_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1;
use wayland_protocols_wlr::foreign_toplevel::v1::server::zwlr_foreign_toplevel_manager_v1;
use wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1;

/// Minimal Qt Wayland greeter surface contract. No desktop, capture,
/// input-method, selection, privileged shell or XWayland globals.
pub(super) fn register_greeter_globals(display: &DisplayHandle) {
    display.create_global::<CompositorState, wl_compositor::WlCompositor, _>(versions::WL_COMPOSITOR, ());
    display.create_global::<CompositorState, wl_subcompositor::WlSubcompositor, _>(versions::WL_SUBCOMPOSITOR, ());
    display.create_global::<CompositorState, wl_shm::WlShm, _>(versions::WL_SHM, ());
    display.create_global::<CompositorState, wl_seat::WlSeat, _>(versions::WL_SEAT, ());
    display.create_global::<CompositorState, xdg_wm_base::XdgWmBase, _>(versions::XDG_WM_BASE, ());
    display.create_global::<CompositorState, wp_viewporter::WpViewporter, _>(versions::WP_VIEWPORTER, ());
    display.create_global::<CompositorState, wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _>(versions::WP_FRACTIONAL_SCALE_MANAGER_V1, ());
    display.create_global::<CompositorState, wp_presentation::WpPresentation, _>(versions::WP_PRESENTATION, ());
    display.create_global::<CompositorState, zxdg_output_manager_v1::ZxdgOutputManagerV1, _>(versions::ZXDG_OUTPUT_MANAGER_V1, ());
    display.create_global::<CompositorState, zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _>(versions::ZXDG_DECORATION_MANAGER_V1, ());
    display.create_global::<CompositorState, wp_cursor_shape_manager_v1::WpCursorShapeManagerV1, _>(versions::WP_CURSOR_SHAPE_MANAGER_V1, ());
    crate::compositor::single_pixel_buffer::register_single_pixel_buffer_global(display);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn register_minimum_globals(
    display: &DisplayHandle,
    gpu_capabilities: &GpuProtocolCapabilities,
    gpu_buffers_enabled: bool,
    input_capabilities: InputProtocolCapabilities,
    selection_capabilities: SelectionProtocolCapabilities,
    renderer_capabilities: RendererProtocolCapabilities,
    frame_pacing_capabilities: FramePacingProtocolCapabilities,
    presentation_capabilities: PresentationProtocolCapabilities,
    xwayland_global_data: XwaylandShellGlobalData,
) {
    debug_assert!(
        versions::all_globals()
            .iter()
            .all(|global| global.version > 0 && !global.interface.is_empty())
    );
    display.create_global::<CompositorState, wl_compositor::WlCompositor, _>(
        versions::WL_COMPOSITOR,
        (),
    );
    display.create_global::<CompositorState, wl_subcompositor::WlSubcompositor, _>(
        versions::WL_SUBCOMPOSITOR,
        (),
    );
    if selection_capabilities.clipboard {
        display.create_global::<CompositorState, wl_data_device_manager::WlDataDeviceManager, _>(
            versions::WL_DATA_DEVICE_MANAGER,
            (),
        );
    }
    display.create_global::<CompositorState, wayland_protocols::xdg::toplevel_icon::v1::server::xdg_toplevel_icon_manager_v1::XdgToplevelIconManagerV1, _>(1, ());
    display.create_global::<CompositorState, wl_shm::WlShm, _>(versions::WL_SHM, ());
    display.create_global::<CompositorState, wp_viewporter::WpViewporter, _>(
        versions::WP_VIEWPORTER,
        (),
    );
    display.create_global::<
        CompositorState,
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _,
    >(versions::WP_FRACTIONAL_SCALE_MANAGER_V1, ());
    display.create_global::<CompositorState, wp_presentation::WpPresentation, _>(
        versions::WP_PRESENTATION,
        (),
    );
    display.create_global::<CompositorState, zwlr_layer_shell_v1::ZwlrLayerShellV1, _>(
        versions::ZWLR_LAYER_SHELL_V1,
        (),
    );
    crate::compositor::session_lock::register_session_lock_global(display);
    crate::compositor::idle_notify::register_idle_notifier_global(display);
    crate::compositor::image_copy_capture::register_image_copy_capture_globals(display);
    crate::compositor::pointer_gestures::register_pointer_gestures_global(display);
    crate::compositor::text_input::register_text_input_globals(display);
    crate::compositor::single_pixel_buffer::register_single_pixel_buffer_global(display);
    crate::compositor::color_representation::register_global(display);
    display.create_global::<CompositorState,
        wayland_protocols::wp::alpha_modifier::v1::server::wp_alpha_modifier_v1::WpAlphaModifierV1, _
    >(versions::WP_ALPHA_MODIFIER_V1, ());
    crate::compositor::xdg_foreign::register_xdg_foreign_globals(display);
    crate::compositor::xdg_toplevel_drag::register_toplevel_drag_global(display);
    display.create_global::<CompositorState,
        wayland_protocols::xdg::dialog::v1::server::xdg_wm_dialog_v1::XdgWmDialogV1, _
    >(versions::XDG_WM_DIALOG_V1, ());
    crate::compositor::security_context::register_security_context_global(display);
    display.create_global::<CompositorState, zxdg_output_manager_v1::ZxdgOutputManagerV1, _>(
        versions::ZXDG_OUTPUT_MANAGER_V1,
        (),
    );
    if renderer_capabilities.color_management {
        color::register_color_management_global(display);
    }
    if renderer_capabilities.background_effect {
        display.create_global::<
            CompositorState,
            ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
            _,
        >(versions::EXT_BACKGROUND_EFFECT_MANAGER_V1, ());
    }
    if input_capabilities.relative_pointer {
        display.create_global::<
            CompositorState,
            zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
            _,
        >(versions::ZWP_RELATIVE_POINTER_MANAGER_V1, ());
    }
    if input_capabilities.pointer_constraints {
        display.create_global::<
            CompositorState,
            zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
            _,
        >(versions::ZWP_POINTER_CONSTRAINTS_V1, ());
    }
    if input_capabilities.pointer_warp {
        display.create_global::<CompositorState, wp_pointer_warp_v1::WpPointerWarpV1, _>(
            versions::WP_POINTER_WARP_V1,
            (),
        );
    }
    if input_capabilities.cursor_shape {
        display.create_global::<
            CompositorState,
            wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
            _,
        >(versions::WP_CURSOR_SHAPE_MANAGER_V1, ());
    }
    if input_capabilities.idle_inhibit {
        display.create_global::<
            CompositorState,
            zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
            _,
        >(versions::ZWP_IDLE_INHIBIT_MANAGER_V1, ());
    }
    if input_capabilities.keyboard_shortcuts_inhibit {
        display.create_global::<
            CompositorState,
            zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
            _,
        >(versions::ZWP_KEYBOARD_SHORTCUTS_INHIBIT_MANAGER_V1, ());
    }
    if selection_capabilities.primary_selection {
        display.create_global::<
            CompositorState,
            zwp_primary_selection_device_manager_v1::ZwpPrimarySelectionDeviceManagerV1,
            _,
        >(versions::ZWP_PRIMARY_SELECTION_DEVICE_MANAGER_V1, ());
    }
    if selection_capabilities.data_control {
        display.create_global::<
            CompositorState,
            ext_data_control_manager_v1::ExtDataControlManagerV1,
            _,
        >(versions::EXT_DATA_CONTROL_MANAGER_V1, ());
        display.create_global::<
            CompositorState,
            crate::astrea_clipboard_persistence::server::astrea_clipboard_persistence_v1::AstreaClipboardPersistenceV1,
            _,
        >(versions::ASTREA_CLIPBOARD_PERSISTENCE_V1, ());
    }
    if frame_pacing_capabilities.fifo {
        display.create_global::<CompositorState, wp_fifo_manager_v1::WpFifoManagerV1, _>(
            versions::WP_FIFO_MANAGER_V1,
            (),
        );
    }
    if frame_pacing_capabilities.commit_timing {
        display.create_global::<
            CompositorState,
            wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
            _,
        >(versions::WP_COMMIT_TIMING_MANAGER_V1, ());
    }
    if presentation_capabilities.tearing_control {
        display.create_global::<
            CompositorState,
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            _,
        >(versions::WP_TEARING_CONTROL_MANAGER_V1, ());
    }
    if presentation_capabilities.content_type {
        display.create_global::<
            CompositorState,
            wp_content_type_manager_v1::WpContentTypeManagerV1,
            _,
        >(versions::WP_CONTENT_TYPE_MANAGER_V1, ());
    }
    display
        .create_global::<CompositorState, zxdg_decoration_manager_v1::ZxdgDecorationManagerV1, _>(
            versions::ZXDG_DECORATION_MANAGER_V1,
            (),
        );
    if gpu_buffers_enabled {
        server_gpu_globals::register_gpu_buffer_globals(display, gpu_capabilities);
    }
    display.create_global::<CompositorState, xdg_activation_v1::XdgActivationV1, _>(
        versions::XDG_ACTIVATION_V1,
        (),
    );
    display
        .create_global::<CompositorState, astrea_shortcuts_manager_v1::AstreaShortcutsManagerV1, _>(
            versions::ASTREA_SHORTCUTS_MANAGER_V1,
            (),
        );
    display.create_global::<
        CompositorState,
        astrea_shell_auth_manager_v1::AstreaShellAuthManagerV1,
        _,
    >(versions::ASTREA_SHELL_AUTH_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        astrea_screen_capture_manager_v1::AstreaScreenCaptureManagerV1,
        _,
    >(versions::ASTREA_SCREEN_CAPTURE_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        astrea_shell_control_manager_v1::AstreaShellControlManagerV1,
        _,
    >(versions::ASTREA_SHELL_CONTROL_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        crate::astrea_overview::server::astrea_overview_manager_v1::AstreaOverviewManagerV1,
        _,
    >(versions::ASTREA_OVERVIEW_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        crate::astrea_outside_press::server::astrea_outside_press_manager_v1::AstreaOutsidePressManagerV1,
        _,
    >(versions::ASTREA_OUTSIDE_PRESS_MANAGER_V1, ());
    display
        .create_global::<CompositorState, zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1, _>(
            versions::ZWLR_SCREENCOPY_MANAGER_V1,
            (),
        );
    display.create_global::<
        CompositorState,
        zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1,
        _,
    >(versions::ZWLR_FOREIGN_TOPLEVEL_MANAGER_V1, ());
    display.create_global::<
        CompositorState,
        wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1,
        _,
    >(versions::EXT_FOREIGN_TOPLEVEL_LIST_V1, ());
    if renderer_capabilities.background_effect {
        display
            .create_global::<CompositorState, astrea_effects_manager_v1::AstreaEffectsManagerV1, _>(
                versions::ASTREA_EFFECTS_MANAGER_V1,
                (),
            );
        display.create_global::<
            CompositorState,
            astrea_background_effect_coverage_manager_v1::AstreaBackgroundEffectCoverageManagerV1,
            _,
        >(versions::ASTREA_BACKGROUND_EFFECT_COVERAGE_MANAGER_V1, ());
    }
    display
        .create_global::<CompositorState, astrea_toplevel_manager_v1::AstreaToplevelManagerV1, _>(
            versions::ASTREA_TOPLEVEL_MANAGER_V1,
            (),
        );
    display.create_global::<CompositorState, xdg_wm_base::XdgWmBase, _>(versions::XDG_WM_BASE, ());
    display.create_global::<CompositorState, ext_workspace_manager_v1::ExtWorkspaceManagerV1, _>(
        versions::EXT_WORKSPACE_MANAGER_V1,
        (),
    );
    display.create_global::<CompositorState, wl_seat::WlSeat, _>(versions::WL_SEAT, ());
    display.create_global::<CompositorState, xwayland_shell_v1::XwaylandShellV1, _>(
        versions::XWAYLAND_SHELL_V1,
        xwayland_global_data,
    );
}
