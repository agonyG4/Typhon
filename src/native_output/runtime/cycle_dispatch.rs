use super::cursor_cycle::{apply_cursor_position, resolve_native_cursor_for_server};
use super::planner::{
    cursor_primary_ordering_target, pending_fixed_target_for_scanout,
    plan_runtime_cursor_service_opportunity,
};
use super::*;

use oblivion_one::compositor::MaterialSetError;
use oblivion_one::compositor::{
    DirectScanoutEffectDoctorDetails, DirectScanoutFeedbackCapabilities,
    DirectScanoutSceneAnalysis, KeyboardBindingModifierMask, KeyboardBindingSymbol,
    KeyboardBindingTranslation, SurfaceRenderBackend,
};
use oblivion_one::control::{
    ControlCommand, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use oblivion_one::control_snapshots::{
    ActiveWindowSnapshot, ControlStatusSnapshot, DecorationThemeListSnapshot,
    DecorationThemeSnapshot, DoctorCheck, DoctorSeverity, DoctorSnapshot, FeatureState,
    FeatureStateSnapshot, ModeSnapshot, OutputListSnapshot, OutputModeSnapshot,
    OutputMutationCapabilitiesSnapshot, OutputSnapshot, OutputTransactionSnapshot,
    OutputTransactionStateSnapshot, OutputTransformSnapshot, PositionSnapshot,
    ScaleMutationCapabilitySnapshot, StatusSnapshot, TransformMutationCapabilitySnapshot,
    TrustedEffectsReloadSnapshot, VersionSnapshot, XwaylandStatusSnapshot,
};
use oblivion_one::cursor_manager::{
    CursorIoError, CursorIoOperation, CursorIoSubmitError, CursorJobId, CursorMutationKind,
};
use oblivion_one::native::event_loop::NativeWakeup;
use oblivion_one::render_backend::buffer::{DrmFormat, SurfaceBufferSource};
use serde::{Deserialize, Deserializer};

#[inline]
fn input_requires_full_server_progression(
    dispatch_wayland: bool,
    may_change_pointer_constraints: bool,
) -> bool {
    may_change_pointer_constraints && !dispatch_wayland
}

#[inline]
const fn should_service_input_deadline(service_due: bool, input_backlog_pending: bool) -> bool {
    service_due && !input_backlog_pending
}

fn native_keyboard_symbolic_snapshot(
    translation: KeyboardBindingTranslation,
) -> crate::native_output::input::KeyboardSymbolicSnapshot {
    fn identity(
        symbol: KeyboardBindingSymbol,
    ) -> crate::native_output::input::KeyboardSymbolicIdentity {
        use crate::native_output::input::{BindingKeySym, ModifierMask};

        let mut modifiers = ModifierMask::EMPTY;
        if symbol
            .modifiers
            .contains(KeyboardBindingModifierMask::SHIFT)
        {
            modifiers = modifiers | ModifierMask::SHIFT;
        }
        if symbol.modifiers.contains(KeyboardBindingModifierMask::CTRL) {
            modifiers = modifiers | ModifierMask::CTRL;
        }
        if symbol.modifiers.contains(KeyboardBindingModifierMask::ALT) {
            modifiers = modifiers | ModifierMask::ALT;
        }
        if symbol.modifiers.contains(KeyboardBindingModifierMask::LOGO) {
            modifiers = modifiers | ModifierMask::SUPER;
        }
        crate::native_output::input::KeyboardSymbolicIdentity {
            keysym: BindingKeySym::new(symbol.keysym),
            modifiers,
        }
    }

    crate::native_output::input::KeyboardSymbolicSnapshot {
        raw: translation.raw.map(identity),
        translated: translation.translated.map(identity),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NativePreReadInputDecision {
    ReadWayland,
    PromoteInputEpoch,
    NoGate,
}

fn decide_native_pre_read_input(
    dispatch_wayland: bool,
    service_input: bool,
    input_ready: bool,
) -> NativePreReadInputDecision {
    if !dispatch_wayland || service_input {
        NativePreReadInputDecision::NoGate
    } else if input_ready {
        NativePreReadInputDecision::PromoteInputEpoch
    } else {
        NativePreReadInputDecision::ReadWayland
    }
}

fn promote_native_input_before_wayland_read<E>(
    dispatch_wayland: bool,
    service_input: &mut bool,
    input_ready: impl FnOnce() -> Result<bool, E>,
) -> Result<NativePreReadInputDecision, E> {
    if !dispatch_wayland || *service_input {
        return Ok(NativePreReadInputDecision::NoGate);
    }

    let decision = decide_native_pre_read_input(dispatch_wayland, *service_input, input_ready()?);
    if matches!(decision, NativePreReadInputDecision::PromoteInputEpoch) {
        *service_input = true;
    }
    Ok(decision)
}

fn timing_transition(transition: NativeInputRoutingTransition) -> NativePointerTimingTransition {
    match transition {
        NativeInputRoutingTransition::LockedActivated(_) => {
            NativePointerTimingTransition::LockedActivated
        }
        NativeInputRoutingTransition::LockedDeactivated(_) => {
            NativePointerTimingTransition::LockedDeactivated
        }
        NativeInputRoutingTransition::ConfinedActivated(_) => {
            NativePointerTimingTransition::ConfinedActivated
        }
        NativeInputRoutingTransition::ConfinedDeactivated(_) => {
            NativePointerTimingTransition::ConfinedDeactivated
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct NativeWaylandInputDispatchOutcome {
    pub(super) pacing_readiness_changed: bool,
    pub(super) routing_transition: Option<NativeInputRoutingTransition>,
    pub(super) vt_switch_requested: Option<u8>,
}

fn settle_native_pointer_constraint_backend_requests(
    input_epoch: &NativeInputEpoch,
    server: &mut OwnCompositorServer,
    backend: &mut NativePointerConstraintBackend,
    input_state: &mut NativeInputState,
    cursor_mode: NativeCursorRenderMode,
    settlement_point: NativeInputConstraintSettlementPoint,
    timing_enabled: bool,
) -> NativeResult<NativePointerConstraintSettlementOutcome> {
    if !input_epoch.constraint_settlement_allowed() {
        let pending = server.pointer_constraint_backend_request_count();
        native_pointer_debug_log_lazy(|| {
            format!(
                "pointer.constraint deferred epoch={:?} reason=input_epoch_active pending={}",
                input_epoch.active_id(),
                pending,
            )
        });
        return Ok(NativePointerConstraintSettlementOutcome::default());
    }
    process_native_pointer_constraint_backend_requests(
        server,
        backend,
        input_state,
        cursor_mode,
        settlement_point,
        timing_enabled,
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyCursorArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectsPlannerArgs {
    planner: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectsPassesArgs {
    /// 0 restores the default; absent only reports.
    #[serde(default)]
    passes: Option<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WallframeSnapshotArgs {
    path: String,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    stop: bool,
    #[serde(default)]
    output_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectsRetainedArgs {
    #[serde(default)]
    enabled: Option<bool>,
    /// Frames of per-frame scene trace to log to stderr.
    #[serde(default)]
    trace: Option<u64>,
    /// Output pixel read back after each traced frame.
    #[serde(default)]
    probe: Option<(u32, u32)>,
    /// Probe block size; larger than 1x1 also dumps PPM frames.
    #[serde(default)]
    probe_size: Option<(u32, u32)>,
    #[serde(default)]
    exec: Option<bool>,
    /// Force every frame to repaint in full (buffer age ignored).
    #[serde(default)]
    full_repaint: Option<bool>,
    /// Release superseded client DMA-BUFs at their last use.
    #[serde(default)]
    early_release: Option<bool>,
    /// Allow shared (precomputed) window and shell backdrops.
    #[serde(default)]
    shared: Option<bool>,
    #[serde(default)]
    checkpoint: Option<bool>,
    #[serde(default)]
    fusion: Option<bool>,
    #[serde(default)]
    coverage: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OutputConfigureArgs {
    version: u8,
    output_id: String,
    base_configuration_generation: u64,
    mode_id: u32,
    scale_milli: u32,
    transform: OutputTransformSnapshot,
    #[serde(default)]
    color_depth_bits: Option<u8>,
}

impl OutputConfigureArgs {
    fn valid(&self) -> bool {
        self.version == 1
            && !self.output_id.is_empty()
            && self.base_configuration_generation > 0
            && self.mode_id > 0
            && self.scale_milli > 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutputConfigureValidationError {
    code: ControlErrorCode,
    message: &'static str,
}

fn validate_output_configuration_change(
    args: &OutputConfigureArgs,
    expected_output_id: &str,
    output_available: bool,
    current: NativeAppliedOutputConfiguration,
    generation: OutputConfigurationGeneration,
    public_modes: &[OutputModeSnapshot],
    mode_inventory: &NativeOutputModeInventory,
    mutation_busy: bool,
    mode_selection_supported: bool,
    supported_color_depths: &[OutputColorDepth],
) -> Result<Option<NativeAppliedOutputConfiguration>, OutputConfigureValidationError> {
    let reject = |code, message| Err(OutputConfigureValidationError { code, message });

    if !args.valid() {
        return reject(
            ControlErrorCode::InvalidArgument,
            "invalid output configuration request",
        );
    }
    let requested_color_depth = match args.color_depth_bits {
        None => current.color_depth,
        Some(bits) => match OutputColorDepth::from_bits(bits) {
            Some(depth) => depth,
            None => {
                return reject(
                    ControlErrorCode::InvalidArgument,
                    "invalid output color depth",
                );
            }
        },
    };
    if !output_available || args.output_id != expected_output_id {
        return reject(
            ControlErrorCode::UnknownOutput,
            "the requested output is not available",
        );
    }
    if args.base_configuration_generation != generation.get() {
        return reject(
            ControlErrorCode::StaleOutputGeneration,
            "the output configuration generation has changed",
        );
    }

    let mode_is_in_public_projection =
        args.mode_id == current.mode_id || public_modes.iter().any(|mode| mode.id == args.mode_id);
    let mode = match mode_inventory.resolve(generation, args.mode_id) {
        Ok(mode) if mode_is_in_public_projection => *mode,
        _ => {
            return reject(
                ControlErrorCode::UnknownOutputMode,
                "the mode ID is not part of this output configuration generation",
            );
        }
    };

    if mutation_busy {
        return reject(
            ControlErrorCode::OutputTransactionActive,
            "an output configuration transaction is already active",
        );
    }

    let no_change = args.mode_id == current.mode_id
        && args.scale_milli == current.scale_milli
        && args.transform == current.transform
        && requested_color_depth == current.color_depth;
    if no_change {
        return Ok(None);
    }

    if args.scale_milli != current.scale_milli {
        return reject(
            ControlErrorCode::UnsupportedOutputScale,
            "canonical output scale mutation is unavailable",
        );
    }
    if args.transform != current.transform {
        return reject(
            ControlErrorCode::UnsupportedOutputTransform,
            "canonical output transform mutation is unavailable",
        );
    }
    if requested_color_depth != current.color_depth
        && !supported_color_depths.contains(&requested_color_depth)
    {
        return reject(
            ControlErrorCode::UnsupportedOutputMode,
            "the requested color depth is unavailable for this output",
        );
    }
    if !mode_selection_supported {
        return reject(
            ControlErrorCode::UnsupportedOutputMode,
            "runtime mode selection is unavailable for this output backend",
        );
    }
    // A virtual resolution composes at a size other than the mode; runtime
    // modesets only drive mode-sized frames, so it is fixed for the session.
    if current.width != u32::from(current.mode.hdisplay)
        || current.height != u32::from(current.mode.vdisplay)
    {
        return reject(
            ControlErrorCode::UnsupportedOutputMode,
            "runtime mode selection is unavailable while a virtual resolution is active",
        );
    }

    Ok(Some(NativeAppliedOutputConfiguration {
        connector_id: current.connector_id,
        crtc_id: current.crtc_id,
        mode_id: mode.id,
        mode: mode.mode,
        width: u32::from(mode.mode.hdisplay),
        height: u32::from(mode.mode.vdisplay),
        scale_milli: current.scale_milli,
        transform: current.transform,
        color_depth: requested_color_depth,
    }))
}

fn material_program_get_args_are_empty(args: serde_json::Value) -> bool {
    serde_json::from_value::<EmptyCursorArgs>(args).is_ok()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyKeyboardLayoutArgs {}

#[cfg(test)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WindowDecorationPolicySetArgs {
    id: u64,
    policy: String,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnimationConfigurationSetArgs {
    version: u32,
    enabled: bool,
    #[serde(default = "default_true")]
    animate_maximized_window_open: bool,
    #[serde(default)]
    slide_wallpaper: bool,
    #[serde(default = "default_true")]
    click_wallpaper_reveals_desktop: bool,
    #[serde(default = "default_true")]
    follow_moved_window: bool,
    #[serde(default = "default_true")]
    multiple_special_workspaces: bool,
    #[serde(default = "default_true")]
    window_slide_back: bool,
    #[serde(default = "default_true")]
    fullscreen_workspace: bool,
    #[serde(default)]
    cursor_shake: oblivion_one::cursor_magnifier::ShakeCursorSettings,
    preset: String,
    speed: f64,
    #[serde(default)]
    overrides: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    slot_speeds: std::collections::BTreeMap<String, f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyboardLayoutSetArgs {
    index: u32,
}

#[derive(Debug)]
struct RequiredNullable<T>(Option<T>);

impl<'de, T> Deserialize<'de> for RequiredNullable<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Option::<T>::deserialize(deserializer).map(Self)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KeyboardConfigurationSetArgs {
    rules: RequiredNullable<String>,
    model: RequiredNullable<String>,
    layout: String,
    variant: RequiredNullable<String>,
    options: RequiredNullable<String>,
    repeat_rate: i32,
    repeat_delay: i32,
    default_layout_index: u32,
    #[serde(default)]
    num_lock: bool,
}

impl KeyboardConfigurationSetArgs {
    fn into_config(self) -> oblivion_one::compositor::KeyboardConfig {
        oblivion_one::compositor::KeyboardConfig {
            rules: self.rules.0,
            model: self.model.0,
            layout: self.layout,
            variant: self.variant.0,
            options: self.options.0,
            repeat_rate: self.repeat_rate,
            repeat_delay: self.repeat_delay,
            default_layout_index: self.default_layout_index,
            num_lock: self.num_lock,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorThemeArgs {
    theme: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorSizeArgs {
    size_px: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorSetArgs {
    theme: String,
    size_px: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecorationThemeArgs {
    theme: String,
}

fn dispatch_keyboard_layout_command(
    server: &mut OwnCompositorServer,
    command: ControlCommand,
    request: ControlRequest,
) -> ControlResponse {
    let result = match command {
        ControlCommand::KeyboardLayoutGet => {
            if serde_json::from_value::<EmptyKeyboardLayoutArgs>(request.args).is_err() {
                return keyboard_layout_argument_failure(request.id);
            }
            server.keyboard_layout_snapshot()
        }
        ControlCommand::KeyboardLayoutNext => {
            if serde_json::from_value::<EmptyKeyboardLayoutArgs>(request.args).is_err() {
                return keyboard_layout_argument_failure(request.id);
            }
            server.next_keyboard_layout()
        }
        ControlCommand::KeyboardLayoutPrevious => {
            if serde_json::from_value::<EmptyKeyboardLayoutArgs>(request.args).is_err() {
                return keyboard_layout_argument_failure(request.id);
            }
            server.previous_keyboard_layout()
        }
        ControlCommand::KeyboardLayoutSet => {
            let args = match serde_json::from_value::<KeyboardLayoutSetArgs>(request.args) {
                Ok(args) => args,
                Err(_) => return keyboard_layout_argument_failure(request.id),
            };
            server.set_keyboard_layout(args.index)
        }
        _ => {
            return ControlResponse::failure(
                request.id,
                ControlError::new(
                    ControlErrorCode::InvalidCommand,
                    "command is not a keyboard layout command",
                ),
            );
        }
    };
    match result {
        Ok(snapshot) => match serde_json::to_value(snapshot) {
            Ok(snapshot) => ControlResponse::success(request.id, snapshot),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "control snapshot failed"),
            ),
        },
        Err(error) => keyboard_layout_failure(request.id, error),
    }
}

fn keyboard_configuration_argument_failure(id: u64) -> ControlResponse {
    ControlResponse::failure(
        id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "invalid keyboard configuration arguments",
        )
        .with_detail("invalid_keyboard_configuration_arguments"),
    )
}

fn keyboard_configuration_failure(
    id: u64,
    error: oblivion_one::compositor::KeyboardConfigurationControlError,
) -> ControlResponse {
    match error {
        oblivion_one::compositor::KeyboardConfigurationControlError::InvalidArgument(message) => {
            ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::InvalidArgument, message)
                    .with_detail("invalid_keyboard_configuration"),
            )
        }
        oblivion_one::compositor::KeyboardConfigurationControlError::Busy => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "keyboard configuration transaction is busy",
                )
                .with_detail("keyboard_configuration_busy"),
            )
        }
        oblivion_one::compositor::KeyboardConfigurationControlError::Unavailable(message) => {
            ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::Internal, message)
                    .with_detail("keyboard_state_unavailable"),
            )
        }
        oblivion_one::compositor::KeyboardConfigurationControlError::Internal(message) => {
            ControlResponse::failure(id, ControlError::new(ControlErrorCode::Internal, message))
        }
    }
}

fn output_mutation_rejection(
    request_id: u64,
    code: oblivion_one::control::ControlErrorCode,
    message: &'static str,
) -> ControlResponse {
    ControlResponse::failure(request_id, ControlError::new(code, message))
}

#[derive(Debug, Clone, Copy)]
enum TriggerLivenessPoint {
    Event(usize),
    BatchEnd,
}

fn reconcile_trigger_liveness(
    server: &mut OwnCompositorServer,
    input_state: &NativeInputState,
    point: TriggerLivenessPoint,
) -> bool {
    let Some(snapshot) = server.window_interaction_debug_snapshot() else {
        return server
            .active_window_interaction_trigger_button()
            .is_some_and(|button| {
                !input_state.is_pointer_button_pressed(button)
                    && server.reconcile_window_interaction_trigger(false)
            });
    };
    let trigger_pressed = snapshot
        .trigger_button
        .is_none_or(|button| input_state.is_pointer_button_pressed(button));
    if let Some(trigger_button) = snapshot.trigger_button
        && !trigger_pressed
    {
        resize_debug_log(|| {
            let after_event = match point {
                TriggerLivenessPoint::Event(event_index) => format!("event_index={event_index}"),
                TriggerLivenessPoint::BatchEnd => "batch_end".to_string(),
            };
            format!(
                "event=trigger_mismatch interaction_id={} trigger_button={} physical_pressed=false pressed_buttons={:?} after_event={after_event}",
                snapshot.interaction_id,
                trigger_button,
                input_state.pressed_pointer_buttons_snapshot(),
            )
        });
    };
    server.reconcile_window_interaction_trigger(trigger_pressed)
}

mod control_commands;
mod control_service;
mod cursor;
mod input_dispatch;
mod keyboard;
mod output_control;
mod responses;
use responses::*;
mod doctor;
use doctor::*;

#[cfg(test)]
mod cursor_doctor_tests;
#[cfg(test)]
mod output_configuration_validation_tests;
#[cfg(test)]
mod tests;
