
use super::*;

fn native_mode(width: u16, height: u16, clock: u32) -> drm_sys::drm_mode_modeinfo {
    drm_sys::drm_mode_modeinfo {
        clock,
        hdisplay: width,
        hsync_start: width + 8,
        hsync_end: width + 16,
        htotal: width + 32,
        vdisplay: height,
        vsync_start: height + 2,
        vsync_end: height + 4,
        vtotal: height + 8,
        vrefresh: 60,
        ..Default::default()
    }
}

fn current_configuration() -> NativeAppliedOutputConfiguration {
    NativeAppliedOutputConfiguration {
        connector_id: 11,
        crtc_id: 12,
        mode_id: 1,
        mode: native_mode(1920, 1080, 148_352),
        width: 1920,
        height: 1080,
        scale_milli: 1000,
        transform: OutputTransformSnapshot::Normal,
        color_depth: OutputColorDepth::Bits8,
    }
}

fn test_inventory() -> (
    Vec<oblivion_one::control_snapshots::OutputModeSnapshot>,
    NativeOutputModeInventory,
) {
    let generation = OutputConfigurationGeneration::initial();
    let native_modes = [
        native_mode(1920, 1080, 148_352),
        native_mode(1280, 720, 74_176),
    ];
    let projected = vec![
        oblivion_one::control_snapshots::OutputModeSnapshot {
            id: 1,
            width: 1920,
            height: 1080,
            refresh_millihz: 60_000,
            preferred: true,
            interlaced: false,
        },
        oblivion_one::control_snapshots::OutputModeSnapshot {
            id: 2,
            width: 1280,
            height: 720,
            refresh_millihz: 60_000,
            preferred: false,
            interlaced: false,
        },
    ];
    (
        projected,
        NativeOutputModeInventory::from_native_modes(generation, &native_modes),
    )
}

fn args(mode_id: u32) -> OutputConfigureArgs {
    OutputConfigureArgs {
        version: 1,
        output_id: String::from("output-11"),
        base_configuration_generation: OutputConfigurationGeneration::initial().get(),
        mode_id,
        scale_milli: 1000,
        transform: OutputTransformSnapshot::Normal,
        color_depth_bits: None,
    }
}

const BOTH_COLOR_DEPTHS: [OutputColorDepth; 2] =
    [OutputColorDepth::Bits8, OutputColorDepth::Bits10];

fn validate(
    args: &OutputConfigureArgs,
    mutation_busy: bool,
    mode_selection_supported: bool,
) -> Result<Option<NativeAppliedOutputConfiguration>, OutputConfigureValidationError> {
    validate_with_depths(
        args,
        current_configuration(),
        mutation_busy,
        mode_selection_supported,
        &BOTH_COLOR_DEPTHS,
    )
}

fn validate_with_depths(
    args: &OutputConfigureArgs,
    current: NativeAppliedOutputConfiguration,
    mutation_busy: bool,
    mode_selection_supported: bool,
    supported_color_depths: &[OutputColorDepth],
) -> Result<Option<NativeAppliedOutputConfiguration>, OutputConfigureValidationError> {
    let (public_modes, inventory) = test_inventory();
    validate_output_configuration_change(
        args,
        "output-11",
        true,
        current,
        OutputConfigurationGeneration::initial(),
        &public_modes,
        &inventory,
        mutation_busy,
        mode_selection_supported,
        supported_color_depths,
    )
}

#[test]
fn stale_configuration_generation_rejects_before_unknown_mode_resolution() {
    let mut request = args(99);
    request.base_configuration_generation += 1;

    let error = validate(&request, false, true).unwrap_err();

    assert_eq!(error.code, ControlErrorCode::StaleOutputGeneration);
}

#[test]
fn changed_mode_resolves_to_the_exact_native_timing() {
    let resolved = validate(&args(2), false, true)
        .unwrap()
        .expect("changed mode is queued for asynchronous apply");

    assert_eq!(resolved.mode.clock, 74_176);
    assert_eq!((resolved.width, resolved.height), (1280, 720));
}

#[test]
fn active_mutation_rejects_a_second_changed_request() {
    let error = validate(&args(2), true, true).unwrap_err();

    assert_eq!(error.code, ControlErrorCode::OutputTransactionActive);
}

#[test]
fn atomic_mutation_unavailability_rejects_changed_modes() {
    let error = validate(&args(2), false, false).unwrap_err();

    assert_eq!(error.code, ControlErrorCode::UnsupportedOutputMode);
}

#[test]
fn exact_current_configuration_is_a_noop() {
    assert!(validate(&args(1), false, false).unwrap().is_none());
}

#[test]
fn virtual_resolution_rejects_runtime_mode_and_depth_changes() {
    let mut virtual_current = current_configuration();
    virtual_current.width = 2560;
    virtual_current.height = 1440;
    let mut depth = args(1);
    depth.color_depth_bits = Some(10);

    for request in [args(2), depth] {
        let error =
            validate_with_depths(&request, virtual_current, false, true, &BOTH_COLOR_DEPTHS)
                .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::UnsupportedOutputMode);
    }
    assert!(
        validate_with_depths(&args(1), virtual_current, false, true, &BOTH_COLOR_DEPTHS)
            .unwrap()
            .is_none()
    );
}

#[test]
fn scale_and_transform_changes_are_rejected() {
    let mut scale = args(2);
    scale.scale_milli = 1250;
    assert_eq!(
        validate(&scale, false, true).unwrap_err().code,
        ControlErrorCode::UnsupportedOutputScale
    );

    let mut transform = args(2);
    transform.transform = OutputTransformSnapshot::Rotate90;
    assert_eq!(
        validate(&transform, false, true).unwrap_err().code,
        ControlErrorCode::UnsupportedOutputTransform
    );
}

#[test]
fn depth_only_change_to_a_supported_depth_is_queued() {
    let mut request = args(1);
    request.color_depth_bits = Some(10);

    let resolved = validate(&request, false, true)
        .unwrap()
        .expect("depth-only change is queued");

    assert_eq!(resolved.color_depth, OutputColorDepth::Bits10);
    assert_eq!(resolved.mode_id, 1);
    assert_eq!((resolved.width, resolved.height), (1920, 1080));
}

#[test]
fn unsupported_color_depth_is_rejected() {
    let mut request = args(1);
    request.color_depth_bits = Some(10);

    let error = validate_with_depths(
        &request,
        current_configuration(),
        false,
        true,
        &[OutputColorDepth::Bits8],
    )
    .unwrap_err();

    assert_eq!(error.code, ControlErrorCode::UnsupportedOutputMode);
    assert_eq!(
        error.message,
        "the requested color depth is unavailable for this output"
    );
}

#[test]
fn invalid_color_depth_bits_are_rejected() {
    let mut request = args(1);
    request.color_depth_bits = Some(12);

    let error = validate(&request, false, true).unwrap_err();

    assert_eq!(error.code, ControlErrorCode::InvalidArgument);
    assert_eq!(error.message, "invalid output color depth");
}

#[test]
fn omitted_color_depth_keeps_the_current_depth() {
    let mut ten_bit_current = current_configuration();
    ten_bit_current.color_depth = OutputColorDepth::Bits10;

    assert!(
        validate_with_depths(&args(1), ten_bit_current, false, true, &BOTH_COLOR_DEPTHS)
            .unwrap()
            .is_none()
    );
    assert!(validate(&args(1), false, true).unwrap().is_none());
}
