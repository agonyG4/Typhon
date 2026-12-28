
use super::{
    AnimationConfigurationSetArgs, DirectScanoutCounters, DirectScanoutDoctorFormat,
    DirectScanoutDoctorRuntime, DirectScanoutDoctorScene, EmptyKeyboardLayoutArgs,
    KeyboardConfigurationSetArgs, KeyboardLayoutSetArgs, MaterialSetError,
    NativePreReadInputDecision, WindowDecorationPolicySetArgs, decide_native_pre_read_input,
    dispatch_keyboard_layout_command, format_direct_scanout_doctor_detail,
    format_dmabuf_feedback_source_format, input_requires_full_server_progression,
    keyboard_layout_failure, material_program_get_args_are_empty,
    material_program_parameter_set_failure_response, material_program_selection_response,
    material_program_set_failure_response, material_set_failure_response,
    material_snapshot_response, promote_native_input_before_wayland_read,
    should_service_input_deadline,
};
use crate::native_output::input::NativeInputEpoch;
use oblivion_one::{
    compositor::{KeyboardLayoutControlError, OwnCompositorServer},
    control::{ControlCommand, ControlRequest},
    control_snapshots::FeatureState,
};
use std::sync::Mutex;

static KEYBOARD_LAYOUT_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn legacy_animation_config_set_payload_defaults_policy_on_and_keeps_other_fields() {
    let legacy = serde_json::json!({
        "version": 1,
        "enabled": false,
        "preset": "macos",
        "speed": 1.25,
        "overrides": {"window.open": "window.glide"}
    });
    let args: AnimationConfigurationSetArgs = serde_json::from_value(legacy).unwrap();

    assert!(args.animate_maximized_window_open);
    assert_eq!(args.version, 1);
    assert!(!args.enabled);
    assert_eq!(args.preset, "macos");
    assert_eq!(args.speed, 1.25);
    assert_eq!(args.overrides["window.open"], "window.glide");

    let explicit_off = serde_json::json!({
        "version": 1,
        "enabled": true,
        "preset": "astrea",
        "speed": 1.0,
        "overrides": {"window.open": "window.scale"},
        "animateMaximizedWindowOpen": false
    });
    let args: AnimationConfigurationSetArgs = serde_json::from_value(explicit_off).unwrap();
    assert!(!args.animate_maximized_window_open);
    assert_eq!(args.overrides["window.open"], "window.scale");

    let document = oblivion_one::animation_control::AnimationConfigurationDocument {
        version: args.version,
        enabled: args.enabled,
        animate_maximized_window_open: args.animate_maximized_window_open,
        slide_wallpaper: args.slide_wallpaper,
        click_wallpaper_reveals_desktop: args.click_wallpaper_reveals_desktop,
        follow_moved_window: args.follow_moved_window,
        multiple_special_workspaces: args.multiple_special_workspaces,
        window_slide_back: args.window_slide_back,
        fullscreen_workspace: args.fullscreen_workspace,
        cursor_shake: args.cursor_shake,
        preset: args.preset,
        speed: args.speed,
        overrides: args.overrides,
        slot_speeds: args.slot_speeds,
    };
    let configuration =
        oblivion_one::animation_control::AnimationConfiguration::from_document(document).unwrap();
    assert!(!configuration.animate_maximized_window_open);
    assert!(configuration.enabled);
    assert_eq!(configuration.preset.id(), "astrea");
    assert_eq!(configuration.speed, 1.0);
    assert_eq!(configuration.overrides.len(), 1);
}

#[test]
fn unsupported_material_set_maps_to_invalid_argument_with_matching_id() {
    let response = material_set_failure_response(
        73,
        MaterialSetError::UnsupportedCapability(oblivion_one::material::MaterialDimension::Blur),
    );

    assert_eq!(response.id, 73);
    assert!(!response.ok);
    assert_eq!(
        response.error.unwrap().code,
        oblivion_one::control::ControlErrorCode::InvalidArgument
    );
}

#[test]
fn material_snapshot_response_preserves_authoritative_capabilities() {
    let snapshot = oblivion_one::material::MaterialSnapshot::new(
        12,
        oblivion_one::material::MaterialConfigSource::Runtime,
        oblivion_one::material::MaterialConfiguration::default(),
        oblivion_one::material::MaterialCapabilities::full(),
    )
    .unwrap();
    let response = material_snapshot_response(74, snapshot);

    assert_eq!(response.id, 74);
    assert!(response.ok);
    assert_eq!(
        response.result.unwrap()["capabilities"],
        serde_json::json!({
            "blurOverride": true,
            "saturationOverride": true,
            "noiseOverride": true,
        })
    );
}

#[test]
fn material_program_get_commands_reject_arguments() {
    assert!(material_program_get_args_are_empty(serde_json::json!({})));
    assert!(!material_program_get_args_are_empty(
        serde_json::json!({"unexpected": true})
    ));
}

#[test]
fn material_program_set_returns_the_authoritative_selection_snapshot() {
    let snapshot = oblivion_one::material_program::MaterialProgramSelectionSnapshot {
        generation: 4,
        source: oblivion_one::material_program::MaterialProgramConfigSource::Runtime,
        configuration: oblivion_one::material_program::MaterialProgramConfiguration {
            version: 1,
            requested_program: "glass.liquid".to_owned(),
        },
        effective_program: "glass.liquid".to_owned(),
        registry_generation: 9,
        rendering_available: true,
        fallback_reason: None,
    };
    let expected = serde_json::to_value(&snapshot).unwrap();
    let response = material_program_selection_response(75, snapshot);

    assert_eq!(response.id, 75);
    assert!(response.ok);
    assert_eq!(response.result, Some(expected));
}

#[test]
fn invalid_material_program_selection_maps_to_invalid_argument() {
    let response = material_program_set_failure_response(
        76,
        oblivion_one::compositor::MaterialProgramSetError::UnknownProgram,
    );
    assert_eq!(response.id, 76);
    assert_eq!(
        response.error.unwrap().code,
        oblivion_one::control::ControlErrorCode::InvalidArgument
    );
}

#[test]
fn stale_material_program_parameter_schema_has_a_stable_bounded_detail() {
    let response = material_program_parameter_set_failure_response(
        77,
        oblivion_one::material_program::MaterialProgramParameterMutationError::StaleSchema,
    );
    assert_eq!(response.id, 77);
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(
        error.code,
        oblivion_one::control::ControlErrorCode::InvalidArgument
    );
    assert_eq!(
        error.detail.as_deref(),
        Some("stale_material_program_schema")
    );
}

fn direct_doctor_runtime_for_test() -> DirectScanoutDoctorRuntime {
    DirectScanoutDoctorRuntime {
        direct_pending: false,
        direct_inhibited: false,
        worker_transport: "worker",
        worker_running: true,
        atomic_commit_pending: false,
        ready_frame_queued: false,
        output_render_in_progress: false,
        pending_interactive_visual_work: false,
        session_active: true,
    }
}

#[test]
fn direct_scanout_doctor_detail_reports_scene_blockers_without_candidate() {
    let scene = DirectScanoutDoctorScene {
        scene_candidate: false,
        scene_root: None,
        scanout_source: None,
        group_surfaces: Vec::new(),
        group_surfaces_truncated: false,
        visible_above: Vec::new(),
        visible_above_truncated: false,
        scanout_format: None,
        opacity: "unknown",
        scene_blockers: vec!["application_content_above", "popup_visible"],
        effects_visible_instance_count: 0,
        effects_presentation_instance_count: 0,
        effects_culled_instance_count: 0,
        effects_outside_output_instance_count: 0,
        effects_occluded_instance_count: 0,
        effects_contributing_instance_count: 0,
        effect_requires_composition: false,
        effects: Vec::new(),
        effects_truncated: false,
        semantic_solitary_fullscreen: false,
    };
    let counters = DirectScanoutCounters::default();

    let detail = format_direct_scanout_doctor_detail(
        &scene,
        FeatureState::Configured,
        direct_doctor_runtime_for_test(),
        Some(&counters),
    );

    assert!(detail.contains("scene_candidate=false"));
    assert!(detail.contains("scene_root=none"));
    assert!(detail.contains("opacity=unknown"));
    assert!(detail.contains("scene_blockers=application_content_above,popup_visible"));
    assert!(detail.contains("feature_state=configured"));
}

#[test]
fn direct_scanout_doctor_detail_reports_candidate_and_downstream_counters() {
    let scene = DirectScanoutDoctorScene {
            scene_candidate: true,
            scene_root: Some(42),
            scanout_source: Some(43),
            group_surfaces: vec![
                "{id:42 order:0 backend:xwayland buffer_source:shm format:unknown target:0,0,1920,1080 relation:below_source}"
                    .to_string(),
                "{id:43 order:1 backend:xwayland buffer_source:dmabuf format:0x34324258 target:0,0,1920,1080 relation:source}"
                    .to_string(),
            ],
            group_surfaces_truncated: false,
            visible_above_truncated: false,
            scanout_format: Some(DirectScanoutDoctorFormat {
                fourcc: 0x3432_4258,
                name: "XBGR8888",
                modifier: Some(0x0300_0000_00e0_8014),
                proven_opaque: true,
                primary_plane_supported: Some(true),
            }),
            visible_above: vec![
                "{root:7 kind:layer_shell namespace:astrea-dock layer:top mapped:true geometry:0,0,1920,64 surface_count:1 intersects_output:true}".to_string(),
            ],
            opacity: "opaque_rgb8888",
            scene_blockers: Vec::new(),
            effects_visible_instance_count: 1,
            effects_presentation_instance_count: 1,
            effects_culled_instance_count: 0,
            effects_outside_output_instance_count: 0,
            effects_occluded_instance_count: 1,
            effects_contributing_instance_count: 0,
            effect_requires_composition: false,
            effects: vec![
                "{id:123 program:background_blur anchor:before_surface:7 region:0,0,1920,64 target_surface:7 disposition:occluded_by_scanout_source requires_composition:false}".to_string(),
            ],
            effects_truncated: false,
            semantic_solitary_fullscreen: false,
        };
    let counters = DirectScanoutCounters {
        candidate_checks: 3,
        candidates_accepted: 2,
        import_attempts: 3,
        import_cache_hits: 1,
        import_failures: 1,
        validation_cache_hits: 4,
        validation_cache_misses: 6,
        validation_overlay_bypasses: 2,
        validation_in_fence_bypasses: 1,
        validation_rejection_cooldown_hits: 1,
        pending_prepare_imports: 3,
        pending_prepare_reuses: 2,
        pending_prepare_failures: 1,
        test_only_attempts: 2,
        test_only_rejections: 1,
        real_submit_attempts: 1,
        submit_rejections: 1,
        submissions: 1,
        entries: 1,
        first_blocker: Some("import_failed"),
        last_blocker: Some("test_only_rejected"),
        ..DirectScanoutCounters::default()
    };

    let detail = format_direct_scanout_doctor_detail(
        &scene,
        FeatureState::Available,
        direct_doctor_runtime_for_test(),
        Some(&counters),
    );

    assert!(detail.contains("scene_candidate=true scene_root=42"));
    assert!(detail.contains("scanout_source=43"));
    assert!(detail.contains(
            "scanout_format={fourcc:0x34324258 name:XBGR8888 modifier:0x300000000e08014 proven_opaque:true primary_plane_supported:true}"
        ));
    assert!(detail.contains("namespace:astrea-dock"));
    assert!(detail.contains("effects_visible_instance_count=1"));
    assert!(detail.contains("effects_presentation_instance_count=1"));
    assert!(detail.contains("effects_occluded_instance_count=1"));
    assert!(detail.contains("effects_contributing_instance_count=0"));
    assert!(detail.contains("effect_requires_composition=false"));
    assert!(detail.contains("program:background_blur"));
    assert!(detail.contains("effects_truncated=false"));
    assert!(detail.contains("group_surfaces_truncated=false"));
    assert!(detail.contains("semantic_solitary_fullscreen=false"));
    assert!(detail.contains("candidate_checks:3"));
    assert!(detail.contains("import_failures:1"));
    assert!(detail.contains("import_cache_hits:1"));
    assert!(detail.contains("import_successes_uncached:1"));
    assert!(detail.contains("validation_cache_hits:4"));
    assert!(detail.contains("validation_cache_misses:6"));
    assert!(detail.contains("validation_key_misses:3"));
    assert!(detail.contains("validation_overlay_bypasses:2"));
    assert!(detail.contains("validation_in_fence_bypasses:1"));
    assert!(detail.contains("test_only_total_ns:0"));
    assert!(detail.contains("validation_rejection_cooldown_hits:1"));
    assert!(detail.contains("pending_prepare_imports:3"));
    assert!(detail.contains("pending_prepare_reuses:2"));
    assert!(detail.contains("pending_prepare_failures:1"));
    assert!(detail.contains("test_only_rejections:1"));
    assert!(detail.contains("first_blocker:import_failed"));
    assert!(detail.contains("last_blocker:test_only_rejected"));
}

#[test]
fn direct_scanout_doctor_format_reports_unknown_modifier() {
    let detail = format_direct_scanout_doctor_detail(
        &DirectScanoutDoctorScene {
            scene_candidate: true,
            scene_root: Some(1),
            scanout_source: Some(2),
            group_surfaces: Vec::new(),
            group_surfaces_truncated: false,
            visible_above: Vec::new(),
            visible_above_truncated: false,
            scanout_format: Some(DirectScanoutDoctorFormat {
                fourcc: 0x3432_4258,
                name: "XBGR8888",
                modifier: None,
                proven_opaque: true,
                primary_plane_supported: None,
            }),
            opacity: "opaque_rgb8888",
            scene_blockers: Vec::new(),
            effects_visible_instance_count: 0,
            effects_presentation_instance_count: 0,
            effects_culled_instance_count: 0,
            effects_outside_output_instance_count: 0,
            effects_occluded_instance_count: 0,
            effects_contributing_instance_count: 0,
            effect_requires_composition: false,
            effects: Vec::new(),
            effects_truncated: false,
            semantic_solitary_fullscreen: true,
        },
        FeatureState::Available,
        direct_doctor_runtime_for_test(),
        None,
    );

    assert!(detail.contains("modifier:unknown"));
}

#[test]
fn dmabuf_feedback_doctor_modifier_output_is_bounded_and_deterministic() {
    let modifiers = (0..20).map(|modifier| modifier as u64).collect::<Vec<_>>();

    let output = format_dmabuf_feedback_source_format(Some(0x3432_4258), Some(&modifiers));

    assert!(output.contains("modifiers_truncated:true"));
    assert!(output.contains("0x0000000000000000"));
    assert!(output.contains("0x000000000000000f"));
    assert!(!output.contains("0x0000000000000010"));
}

#[test]
fn direct_scanout_scene_diagnostic_is_derived_only_in_doctor_dispatch() {
    let source = concat!(
        include_str!("control_commands.rs"),
        include_str!("../cycle_dispatch.rs"),
        include_str!("control_service.rs"),
        include_str!("keyboard.rs"),
        include_str!("cursor.rs"),
        include_str!("input_dispatch.rs"),
        include_str!("output_control.rs"),
        include_str!("responses.rs"),
        include_str!("doctor.rs"),
    );
    let scene_analysis_call = ["self.server.", "direct_scanout_scene_analysis()"].concat();

    assert_eq!(source.matches(&scene_analysis_call).count(), 1);
    assert!(
        source
            .find(&scene_analysis_call)
            .expect("doctor scene analysis call")
            > source
                .find("ControlCommand::Doctor")
                .expect("doctor dispatch arm")
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstraintMode {
    None,
    Locked(u64),
    Confined(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConstraintTransition {
    ActivateLocked(u64),
    ActivateConfined(u64),
    Deactivate,
}

#[test]
fn keyboard_layout_control_arguments_are_strict() {
    assert!(serde_json::from_value::<EmptyKeyboardLayoutArgs>(serde_json::json!({})).is_ok());
    assert!(
        serde_json::from_value::<EmptyKeyboardLayoutArgs>(serde_json::json!({"extra": true}))
            .is_err()
    );
    assert!(
        serde_json::from_value::<KeyboardLayoutSetArgs>(serde_json::json!({"index": 1})).is_ok()
    );
    for value in [
        serde_json::json!({}),
        serde_json::json!({"index": 1, "extra": true}),
        serde_json::json!({"index": -1}),
    ] {
        assert!(serde_json::from_value::<KeyboardLayoutSetArgs>(value).is_err());
    }
}

#[test]
fn window_decoration_policy_control_arguments_are_strict() {
    let server = serde_json::from_value::<WindowDecorationPolicySetArgs>(serde_json::json!({
        "id": 7,
        "policy": "server"
    }))
    .expect("server policy arguments");
    assert_eq!(server.id, 7);
    assert_eq!(
        oblivion_one::wm::WindowDecorationPolicy::parse(&server.policy),
        Some(oblivion_one::wm::WindowDecorationPolicy::Server)
    );

    let client_preference =
        serde_json::from_value::<WindowDecorationPolicySetArgs>(serde_json::json!({
            "id": 9,
            "policy": "client_preference"
        }))
        .expect("client preference arguments");
    assert_eq!(
        oblivion_one::wm::WindowDecorationPolicy::parse(&client_preference.policy),
        Some(oblivion_one::wm::WindowDecorationPolicy::ClientPreference)
    );
    assert!(
        serde_json::from_value::<WindowDecorationPolicySetArgs>(serde_json::json!({
            "id": 7,
            "policy": "server",
            "extra": true
        }))
        .is_err()
    );
    assert_eq!(
        oblivion_one::wm::WindowDecorationPolicy::parse("shadow"),
        None
    );
}

#[test]
fn keyboard_layout_errors_keep_protocol_categories() {
    let invalid = keyboard_layout_failure(
        7,
        KeyboardLayoutControlError::InvalidIndex { index: 3, count: 2 },
    );
    assert_eq!(invalid.error.unwrap().code.as_str(), "invalid_argument");
    let unavailable = keyboard_layout_failure(
        8,
        KeyboardLayoutControlError::Unavailable("keyboard state unavailable"),
    );
    let error = unavailable.error.unwrap();
    assert_eq!(error.code.as_str(), "internal");
    assert_eq!(error.detail.as_deref(), Some("keyboard_state_unavailable"));
}

#[test]
fn keyboard_configuration_set_requires_the_complete_typed_document() {
    let valid = serde_json::json!({
        "rules": null,
        "model": null,
        "layout": "us",
        "variant": null,
        "options": null,
        "repeatRate": 25,
        "repeatDelay": 600,
        "defaultLayoutIndex": 0
    });
    assert!(serde_json::from_value::<KeyboardConfigurationSetArgs>(valid.clone()).is_ok());
    for value in [
        serde_json::json!({"layout": "us"}),
        {
            let mut value = valid.clone();
            value["extra"] = serde_json::json!(true);
            value
        },
        {
            let mut value = valid;
            value["repeatRate"] = serde_json::json!("25");
            value
        },
    ] {
        assert!(serde_json::from_value::<KeyboardConfigurationSetArgs>(value).is_err());
    }
}

#[test]
fn keyboard_layout_dispatch_qualifies_the_live_server_sequence() {
    let _guard = KEYBOARD_LAYOUT_ENV_LOCK.lock().unwrap();
    let previous_layout = std::env::var_os("OBLIVION_ONE_XKB_LAYOUT");
    let previous_variant = std::env::var_os("OBLIVION_ONE_XKB_VARIANT");
    let previous_options = std::env::var_os("OBLIVION_ONE_XKB_OPTIONS");
    // SAFETY: this test serializes its process-wide environment changes.
    unsafe {
        std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", "br,us");
        std::env::set_var("OBLIVION_ONE_XKB_VARIANT", "abnt2,");
        std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", "");
    }

    let socket_name = format!(
        "typhon-keyboard-control-dispatch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut server = OwnCompositorServer::bind(&socket_name).unwrap();
    let dispatch = |server: &mut OwnCompositorServer, command, args| {
        dispatch_keyboard_layout_command(
            server,
            command,
            ControlRequest::new(1, command.as_str(), args).unwrap(),
        )
    };
    let snapshot = |response: oblivion_one::control::ControlResponse| {
        assert!(
            response.ok,
            "unexpected control error: {:?}",
            response.error
        );
        serde_json::from_value(response.result.unwrap()).unwrap()
    };

    let initial: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutGet,
        serde_json::json!({}),
    ));
    assert_eq!((initial.effective_index, initial.locked_index), (0, 0));
    assert_eq!(initial.layout_count, 2);

    let selected: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutSet,
        serde_json::json!({"index": 1}),
    ));
    assert_eq!((selected.effective_index, selected.locked_index), (1, 1));

    let queried: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutGet,
        serde_json::json!({}),
    ));
    assert_eq!(queried.locked_index, 1);

    let next: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutNext,
        serde_json::json!({}),
    ));
    assert_eq!(next.locked_index, 0);

    let previous: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutPrevious,
        serde_json::json!({}),
    ));
    assert_eq!(previous.locked_index, 1);

    let no_op: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutSet,
        serde_json::json!({"index": 1}),
    ));
    assert_eq!(no_op, previous);

    let invalid = dispatch(
        &mut server,
        ControlCommand::KeyboardLayoutSet,
        serde_json::json!({"index": 2}),
    );
    assert_eq!(invalid.error.unwrap().code.as_str(), "invalid_argument");
    for (command, args) in [
        (
            ControlCommand::KeyboardLayoutGet,
            serde_json::json!({"extra": true}),
        ),
        (
            ControlCommand::KeyboardLayoutNext,
            serde_json::json!({"extra": true}),
        ),
        (
            ControlCommand::KeyboardLayoutPrevious,
            serde_json::json!({"extra": true}),
        ),
        (ControlCommand::KeyboardLayoutSet, serde_json::json!({})),
        (
            ControlCommand::KeyboardLayoutSet,
            serde_json::json!({"index": -1}),
        ),
        (
            ControlCommand::KeyboardLayoutSet,
            serde_json::json!({"index": 1.5}),
        ),
        (
            ControlCommand::KeyboardLayoutSet,
            serde_json::json!({"index": "1"}),
        ),
        (
            ControlCommand::KeyboardLayoutSet,
            serde_json::json!({"index": 1, "extra": true}),
        ),
    ] {
        let response = dispatch(&mut server, command, args);
        assert_eq!(response.error.unwrap().code.as_str(), "invalid_argument");
    }

    drop(server);
    unsafe {
        std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", "br");
        std::env::set_var("OBLIVION_ONE_XKB_VARIANT", "abnt2");
    }
    let mut single_layout_server = OwnCompositorServer::bind(&socket_name).unwrap();
    for command in [
        ControlCommand::KeyboardLayoutNext,
        ControlCommand::KeyboardLayoutPrevious,
        ControlCommand::KeyboardLayoutSet,
    ] {
        let args = if command == ControlCommand::KeyboardLayoutSet {
            serde_json::json!({"index": 0})
        } else {
            serde_json::json!({})
        };
        let response = dispatch(&mut single_layout_server, command, args);
        let snapshot: oblivion_one::control_snapshots::KeyboardLayoutSnapshot = snapshot(response);
        assert_eq!(snapshot.locked_index, 0);
        assert_eq!(snapshot.layout_count, 1);
    }
    drop(single_layout_server);
    unsafe {
        match previous_layout {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_LAYOUT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_LAYOUT"),
        }
        match previous_variant {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_VARIANT", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_VARIANT"),
        }
        match previous_options {
            Some(value) => std::env::set_var("OBLIVION_ONE_XKB_OPTIONS", value),
            None => std::env::remove_var("OBLIVION_ONE_XKB_OPTIONS"),
        }
    }
}

fn settle_if_allowed(
    epoch: &NativeInputEpoch,
    mode: &mut ConstraintMode,
    transition: ConstraintTransition,
) {
    if !epoch.constraint_settlement_allowed() {
        return;
    }
    *mode = match transition {
        ConstraintTransition::ActivateLocked(generation) => ConstraintMode::Locked(generation),
        ConstraintTransition::ActivateConfined(generation) => ConstraintMode::Confined(generation),
        ConstraintTransition::Deactivate => ConstraintMode::None,
    };
}

fn record_motion(
    epoch: &NativeInputEpoch,
    mode: ConstraintMode,
    delta: f64,
    result: &mut Vec<(Option<u64>, ConstraintMode, f64)>,
) {
    result.push((epoch.active_id(), mode, delta));
}

#[test]
fn current_dispatch_activation_waits_until_the_current_input_epoch_ends() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::None;
    let mut results = Vec::new();
    epoch.begin(false);

    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(7));
    record_motion(&epoch, mode, 60.0, &mut results);
    epoch.finish(false);
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(7));
    epoch.begin(false);
    record_motion(&epoch, mode, 5.0, &mut results);

    assert_eq!(
        results,
        vec![
            (Some(1), ConstraintMode::None, 60.0),
            (Some(2), ConstraintMode::Locked(7), 5.0),
        ]
    );
}

#[test]
fn pre_existing_activation_is_effective_before_the_new_input_epoch() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::None;
    let mut results = Vec::new();

    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(7));
    epoch.begin(false);
    record_motion(&epoch, mode, 60.0, &mut results);

    assert_eq!(results, vec![(Some(1), ConstraintMode::Locked(7), 60.0)]);
}

#[test]
fn protocol_progression_cannot_change_generation_mid_batch() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::None;
    let mut results = Vec::new();
    epoch.begin(false);

    record_motion(&epoch, mode, 10.0, &mut results);
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(8));
    record_motion(&epoch, mode, 50.0, &mut results);
    epoch.finish(false);
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(8));

    assert_eq!(
        results,
        vec![
            (Some(1), ConstraintMode::None, 10.0),
            (Some(1), ConstraintMode::None, 50.0),
        ]
    );
    assert_eq!(mode, ConstraintMode::Locked(8));
}

#[test]
fn protocol_progression_cannot_deactivate_mid_batch() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::Locked(9);
    let mut results = Vec::new();
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(9));
    epoch.begin(false);

    record_motion(&epoch, mode, 10.0, &mut results);
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::Deactivate);
    record_motion(&epoch, mode, 20.0, &mut results);
    epoch.finish(false);
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::Deactivate);
    epoch.begin(false);
    record_motion(&epoch, mode, 5.0, &mut results);

    assert_eq!(
        results,
        vec![
            (Some(1), ConstraintMode::Locked(9), 10.0),
            (Some(1), ConstraintMode::Locked(9), 20.0),
            (Some(2), ConstraintMode::None, 5.0),
        ]
    );
}

#[test]
fn confined_transition_uses_the_same_epoch_boundary() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::None;
    let mut results = Vec::new();
    epoch.begin(false);

    record_motion(&epoch, mode, 10.0, &mut results);
    settle_if_allowed(
        &epoch,
        &mut mode,
        ConstraintTransition::ActivateConfined(11),
    );
    record_motion(&epoch, mode, 20.0, &mut results);
    epoch.finish(false);
    settle_if_allowed(
        &epoch,
        &mut mode,
        ConstraintTransition::ActivateConfined(11),
    );

    assert_eq!(
        results,
        vec![
            (Some(1), ConstraintMode::None, 10.0),
            (Some(1), ConstraintMode::None, 20.0),
        ]
    );
    assert_eq!(mode, ConstraintMode::Confined(11));
}

#[test]
fn a_budget_continuation_keeps_one_constraint_epoch_open() {
    let mut epoch = NativeInputEpoch::default();
    let mut mode = ConstraintMode::None;
    epoch.begin(false);
    epoch.finish(true);
    assert!(epoch.backlog_pending());
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(12));
    let continuation = epoch.begin(true);
    assert_eq!(continuation, 1);
    assert_eq!(mode, ConstraintMode::None);
    epoch.finish(false);
    assert!(!epoch.backlog_pending());
    settle_if_allowed(&epoch, &mut mode, ConstraintTransition::ActivateLocked(12));
    assert_eq!(mode, ConstraintMode::Locked(12));
}

#[test]
fn ordinary_pointer_motion_never_enters_full_server_progression() {
    for _ in 0..1_000 {
        assert!(!input_requires_full_server_progression(false, false));
        assert!(!input_requires_full_server_progression(true, false));
    }
}

#[test]
fn constraint_sensitive_input_keeps_its_narrow_follow_up() {
    assert!(input_requires_full_server_progression(false, true));
    assert!(!input_requires_full_server_progression(true, true));
}

#[test]
fn hardware_backlog_defers_keyboard_repeat_service() {
    assert!(!should_service_input_deadline(true, true));
    assert!(should_service_input_deadline(true, false));
    assert!(!should_service_input_deadline(false, false));
}

#[test]
fn late_input_at_wayland_pre_read_cut_promotes_one_epoch_before_read() {
    let mut order = Vec::new();

    assert_eq!(
        decide_native_pre_read_input(true, false, true),
        NativePreReadInputDecision::PromoteInputEpoch,
    );
    order.push("pre_read_promote");
    order.push("native_epoch");
    order.push("wayland_read");

    assert_eq!(
        order,
        vec!["pre_read_promote", "native_epoch", "wayland_read"]
    );
}

#[test]
fn pre_read_gate_is_skipped_for_existing_input_ownership() {
    assert_eq!(
        decide_native_pre_read_input(true, true, true),
        NativePreReadInputDecision::NoGate
    );
    assert_eq!(
        decide_native_pre_read_input(false, true, true),
        NativePreReadInputDecision::NoGate
    );
    assert_eq!(
        decide_native_pre_read_input(true, false, false),
        NativePreReadInputDecision::ReadWayland
    );
}

#[test]
fn production_pre_read_seam_promotes_input_before_wayland_read() {
    let mut service_input = false;
    let mut order = Vec::new();

    assert_eq!(
        promote_native_input_before_wayland_read(true, &mut service_input, || {
            order.push("pre_read_probe");
            Ok::<bool, std::convert::Infallible>(true)
        },)
        .unwrap(),
        NativePreReadInputDecision::PromoteInputEpoch
    );
    assert!(service_input);
    order.push("native_epoch");
    order.push("wayland_read");

    assert_eq!(
        order,
        vec!["pre_read_probe", "native_epoch", "wayland_read"]
    );
}

#[test]
fn pre_read_seam_reads_wayland_when_input_remains_unavailable() {
    let probe_count = std::cell::Cell::new(0);
    let mut service_input = false;

    let decision = promote_native_input_before_wayland_read(true, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(false)
    })
    .unwrap();

    assert_eq!(decision, NativePreReadInputDecision::ReadWayland);
    assert!(!service_input);
    assert_eq!(probe_count.get(), 1);
}

#[test]
fn pre_read_seam_performs_at_most_one_probe() {
    let probe_count = std::cell::Cell::new(0);
    let mut service_input = false;

    let decision = promote_native_input_before_wayland_read(true, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap();

    assert_eq!(decision, NativePreReadInputDecision::PromoteInputEpoch);
    assert!(service_input);
    assert_eq!(probe_count.get(), 1);
}

#[test]
fn promoted_pre_read_turn_cannot_probe_again_before_wayland_progress() {
    let probe_count = std::cell::Cell::new(0);
    let mut service_input = false;

    let first = promote_native_input_before_wayland_read(true, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap();
    let second = promote_native_input_before_wayland_read(true, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap();

    assert_eq!(first, NativePreReadInputDecision::PromoteInputEpoch);
    assert_eq!(second, NativePreReadInputDecision::NoGate);
    assert_eq!(probe_count.get(), 1);
}

#[test]
fn pre_read_seam_does_not_probe_input_owned_turns() {
    let probe_count = std::cell::Cell::new(0);
    let mut service_input = true;

    let decision = promote_native_input_before_wayland_read(true, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap();

    assert_eq!(decision, NativePreReadInputDecision::NoGate);
    assert_eq!(probe_count.get(), 0);
}

#[test]
fn pre_read_seam_does_not_probe_input_only_turns() {
    let probe_count = std::cell::Cell::new(0);
    let mut service_input = false;

    let decision = promote_native_input_before_wayland_read(false, &mut service_input, || {
        probe_count.set(probe_count.get() + 1);
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap();

    assert_eq!(decision, NativePreReadInputDecision::NoGate);
    assert!(!service_input);
    assert_eq!(probe_count.get(), 0);
}
