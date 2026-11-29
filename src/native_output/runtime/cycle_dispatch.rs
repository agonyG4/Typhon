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
    window_slide_back: bool,
    #[serde(default = "default_true")]
    fullscreen_workspace: bool,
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

impl NativeRuntime {
    pub(super) fn service_control_events(&mut self, wakeup: &NativeWakeup) -> NativeResult<()> {
        if !wakeup.reasons.control() {
            return Ok(());
        }
        let pending = self.control_server.service_events(
            &mut self.event_loop,
            &wakeup.control_events,
            oblivion_one::native::control::MAX_CONTROL_OPERATIONS_PER_CYCLE,
        )?;
        for (token, request) in pending {
            if let Some(response) = self.dispatch_control_command(token, request) {
                self.control_server
                    .queue_response(&mut self.event_loop, token, response)?;
            }
        }
        Ok(())
    }

    pub(super) fn service_cursor_io_completions(
        &mut self,
        wakeup: &NativeWakeup,
    ) -> NativeResult<()> {
        let worker_failed_without_readiness = self
            .cursor_io_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_available());
        if !wakeup.reasons.cursor_io_worker() && !worker_failed_without_readiness {
            return Ok(());
        }
        let terminal_readiness = wakeup.cursor_io_events.iter().any(|event| {
            event.flags & (libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0
        });
        let (notification_error, completion, worker_unavailable) = {
            let Some(worker) = self.cursor_io_worker.as_ref() else {
                return Ok(());
            };
            let notification_error = worker.drain_notification().err();
            let completion = worker.try_completion();
            (notification_error, completion, !worker.is_available())
        };
        if notification_error.is_some() {
            self.cursor_manager.note_worker_notification_failure();
        }
        let mut terminal_failure =
            terminal_readiness || worker_unavailable || notification_error.is_some();
        if let Some(completion) = completion {
            let Some(pending) = self.pending_cursor_job.take() else {
                self.cursor_manager.note_stale_client_completion();
                if terminal_failure {
                    self.disable_cursor_io_worker();
                }
                return Ok(());
            };
            if completion.job_id != pending.job_id {
                self.cursor_manager.note_stale_client_completion();
            } else {
                let response = match completion.result {
                    Ok(prepared) => {
                        let change = self.cursor_manager.publish_prepared(prepared);
                        self.publish_cursor_change(change);
                        cursor_snapshot_response(self, pending.request_id)
                    }
                    Err(error) => {
                        terminal_failure |= matches!(
                            error,
                            CursorIoError::WorkerPanicked | CursorIoError::WorkerUnavailable
                        );
                        self.cursor_manager.note_worker_error(error);
                        cursor_failure(pending.request_id, map_cursor_io_error(error))
                    }
                };
                if !self.control_server.has_client(pending.token) {
                    self.cursor_manager.note_stale_client_completion();
                }
                self.control_server.queue_response(
                    &mut self.event_loop,
                    pending.token,
                    response,
                )?;
            }
        } else if terminal_failure && let Some(pending) = self.pending_cursor_job.take() {
            self.cursor_manager
                .note_worker_error(CursorIoError::WorkerUnavailable);
            let response = ControlResponse::failure(
                pending.request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            );
            if !self.control_server.has_client(pending.token) {
                self.cursor_manager.note_stale_client_completion();
            }
            self.control_server
                .queue_response(&mut self.event_loop, pending.token, response)?;
        }
        if terminal_failure {
            self.disable_cursor_io_worker();
        }
        Ok(())
    }

    fn disable_cursor_io_worker(&mut self) {
        if let Some(token) = self.cursor_io_worker_reactor_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        self.cursor_io_worker.take();
    }

    pub(super) fn service_keyboard_persistence_completions(
        &mut self,
        wakeup: &NativeWakeup,
    ) -> NativeResult<()> {
        let worker_failed_without_readiness = self
            .keyboard_persistence_worker
            .as_ref()
            .is_some_and(|worker| !worker.is_available());
        let worker_ready = wakeup.reasons.keyboard_persistence_worker()
            || !wakeup.keyboard_persistence_events.is_empty()
            || worker_failed_without_readiness;
        if worker_ready {
            let terminal_readiness = wakeup.keyboard_persistence_events.iter().any(|event| {
                event.flags & (libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0
            });
            let (notification_error, completion, worker_unavailable) = {
                let Some(worker) = self.keyboard_persistence_worker.as_ref() else {
                    return self.try_commit_keyboard_configuration();
                };
                let notification_error = worker.drain_notification().err();
                let completion = worker.try_completion();
                (notification_error, completion, !worker.is_available())
            };
            let terminal_failure =
                terminal_readiness || worker_unavailable || notification_error.is_some();
            if let Some(completion) = completion {
                if self
                    .pending_keyboard_job
                    .as_ref()
                    .is_none_or(|pending| pending.job_id != completion.job_id)
                {
                    // A completion from an abandoned job cannot affect the active transaction.
                    if terminal_failure {
                        self.disable_keyboard_persistence_worker();
                    }
                    return self.try_commit_keyboard_configuration();
                }
                match completion.result {
                    Ok(()) => {
                        if self.server.mark_keyboard_configuration_persisted().is_err() {
                            self.fail_keyboard_configuration(
                                ControlErrorCode::Internal,
                                "keyboard configuration persistence acknowledgement failed",
                                "keyboard_configuration_internal",
                            )?;
                        }
                    }
                    Err(error) => {
                        self.server.abort_keyboard_configuration();
                        let pending = self
                            .pending_keyboard_job
                            .take()
                            .expect("keyboard completion had a pending job");
                        let mut response = ControlResponse::failure(
                            pending.request_id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        );
                        if let Some(response_error) = response.error.as_mut() {
                            response_error.detail = Some("keyboard_persistence_failed".to_string());
                        }
                        self.queue_keyboard_response_if_connected(pending.token, response)?;
                    }
                }
                self.try_commit_keyboard_configuration()?;
            } else if terminal_failure && self.pending_keyboard_job.is_some() {
                self.server.abort_keyboard_configuration();
                let pending = self
                    .pending_keyboard_job
                    .take()
                    .expect("keyboard pending job checked above");
                let response = ControlResponse::failure(
                    pending.request_id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "keyboard configuration persistence unavailable",
                    )
                    .with_detail("keyboard_persistence_unavailable"),
                );
                self.queue_keyboard_response_if_connected(pending.token, response)?;
            }
            if terminal_failure {
                self.disable_keyboard_persistence_worker();
            }
        }
        self.try_commit_keyboard_configuration()
    }

    fn try_commit_keyboard_configuration(&mut self) -> NativeResult<()> {
        let should_commit = self.pending_keyboard_job.is_some()
            && self.server.keyboard_configuration_pending_is_persisted()
            && self.server.keyboard_reconfiguration_is_quiescent();
        if !should_commit {
            return Ok(());
        }
        let pending = self
            .pending_keyboard_job
            .take()
            .expect("keyboard commit readiness checked above");
        let response = match self.server.commit_keyboard_configuration() {
            Ok(mutation) => {
                if mutation.repeat_changed {
                    let configuration = &mutation.snapshot.configuration;
                    self.input_state.update_keyboard_repeat_config(
                        KeyboardRepeatConfig::new(
                            configuration.repeat_rate,
                            configuration.repeat_delay,
                        ),
                        monotonic_now_ns()?,
                    );
                }
                match serde_json::to_value(mutation.snapshot) {
                    Ok(snapshot) => ControlResponse::success(pending.request_id, snapshot),
                    Err(_) => ControlResponse::failure(
                        pending.request_id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "keyboard configuration snapshot serialization failed",
                        ),
                    ),
                }
            }
            Err(error) => {
                self.server.abort_keyboard_configuration();
                keyboard_configuration_failure(pending.request_id, error)
            }
        };
        self.queue_keyboard_response_if_connected(pending.token, response)
    }

    fn queue_keyboard_response_if_connected(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        response: ControlResponse,
    ) -> NativeResult<()> {
        if self.control_server.has_client(token) {
            self.control_server
                .queue_response(&mut self.event_loop, token, response)?;
        }
        Ok(())
    }

    fn fail_keyboard_configuration(
        &mut self,
        code: ControlErrorCode,
        message: &'static str,
        detail: &'static str,
    ) -> NativeResult<()> {
        self.server.abort_keyboard_configuration();
        let Some(pending) = self.pending_keyboard_job.take() else {
            return Ok(());
        };
        let mut response =
            ControlResponse::failure(pending.request_id, ControlError::new(code, message));
        if let Some(error) = response.error.as_mut() {
            error.detail = Some(detail.to_string());
        }
        self.queue_keyboard_response_if_connected(pending.token, response)
    }

    fn disable_keyboard_persistence_worker(&mut self) {
        if let Some(token) = self.keyboard_persistence_worker_reactor_token.take() {
            let _ = self.event_loop.unregister(token);
        }
        self.keyboard_persistence_worker.take();
    }

    fn keyboard_configuration_snapshot_response(&mut self, request_id: u64) -> ControlResponse {
        match self.server.keyboard_configuration_snapshot() {
            Ok(snapshot) => match serde_json::to_value(snapshot) {
                Ok(snapshot) => ControlResponse::success(request_id, snapshot),
                Err(_) => ControlResponse::failure(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "keyboard configuration snapshot serialization failed",
                    ),
                ),
            },
            Err(error) => keyboard_configuration_failure(request_id, error),
        }
    }

    fn queue_keyboard_configuration(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        configuration: oblivion_one::compositor::KeyboardConfig,
    ) -> Option<ControlResponse> {
        if self.pending_keyboard_job.is_some() || self.server.keyboard_configuration_pending() {
            return Some(keyboard_configuration_failure(
                request_id,
                oblivion_one::compositor::KeyboardConfigurationControlError::Busy,
            ));
        }
        let preparation = match self
            .server
            .prepare_keyboard_configuration(configuration.clone())
        {
            Ok(preparation) => preparation,
            Err(error) => return Some(keyboard_configuration_failure(request_id, error)),
        };
        if matches!(
            preparation,
            oblivion_one::compositor::KeyboardConfigurationPreparation::NoOp
        ) {
            return Some(self.keyboard_configuration_snapshot_response(request_id));
        }
        let Some(worker) = self.keyboard_persistence_worker.as_ref() else {
            self.server.abort_keyboard_configuration();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "keyboard configuration persistence unavailable",
                )
                .with_detail("keyboard_persistence_unavailable"),
            ));
        };
        let job_id = oblivion_one::keyboard_persistence::KeyboardJobId(self.next_keyboard_job_id);
        self.next_keyboard_job_id = self.next_keyboard_job_id.saturating_add(1);
        if let Err(error) = worker.submit(
            oblivion_one::keyboard_persistence::KeyboardPersistenceOperation::Write {
                job_id,
                configuration,
            },
        ) {
            self.server.abort_keyboard_configuration();
            let (message, detail) = match error {
                oblivion_one::keyboard_persistence::KeyboardPersistenceSubmitError::Busy => (
                    "keyboard configuration persistence is busy",
                    "keyboard_persistence_busy",
                ),
                oblivion_one::keyboard_persistence::KeyboardPersistenceSubmitError::Unavailable => {
                    (
                        "keyboard configuration persistence unavailable",
                        "keyboard_persistence_unavailable",
                    )
                }
            };
            let mut response = ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, message),
            );
            if let Some(error) = response.error.as_mut() {
                error.detail = Some(detail.to_string());
            }
            return Some(response);
        }
        self.pending_keyboard_job = Some(PendingKeyboardJob {
            token,
            request_id,
            job_id,
        });
        None
    }

    fn dispatch_control_command(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request: ControlRequest,
    ) -> Option<ControlResponse> {
        let Some(command) = ControlCommand::parse(&request.command) else {
            return Some(ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::InvalidCommand, "unknown control command"),
            ));
        };
        if command == ControlCommand::WindowMove {
            let (response, moved) = self
                .server
                .dispatch_window_move_control(request.id, request.args);
            if moved {
                self.queued_redraw_requested = true;
            }
            return Some(response);
        }
        if command == ControlCommand::WindowDecorationPolicySet {
            let (response, visual_changed, window_is_x11) = self
                .server
                .dispatch_window_decoration_policy_control(request.id, request.args);
            if visual_changed {
                self.queued_redraw_requested = true;
                if window_is_x11 {
                    match self.dispatch_xwayland_scene_batch() {
                        Ok(repaint_requested) => {
                            self.queued_redraw_requested |= repaint_requested;
                        }
                        Err(error) => {
                            return Some(ControlResponse::failure(
                                request.id,
                                ControlError::new(
                                    ControlErrorCode::Internal,
                                    "failed to configure X11 window decoration frame",
                                )
                                .with_detail(format!("{error:?}")),
                            ));
                        }
                    }
                }
            }
            return Some(response);
        }
        if command == ControlCommand::OutputsConfigure {
            return self.dispatch_output_configure(token, request.id, request.args);
        }
        if matches!(
            command,
            ControlCommand::OutputsConfigureConfirm | ControlCommand::OutputsConfigureRevert
        ) {
            return self.dispatch_output_transaction_command(
                token,
                request.id,
                command,
                request.args,
            );
        }
        if matches!(
            command,
            ControlCommand::KeyboardLayoutGet
                | ControlCommand::KeyboardLayoutNext
                | ControlCommand::KeyboardLayoutPrevious
                | ControlCommand::KeyboardLayoutSet
        ) {
            return Some(dispatch_keyboard_layout_command(
                &mut self.server,
                command,
                request,
            ));
        }
        if command == ControlCommand::KeyboardConfigurationGet {
            if serde_json::from_value::<EmptyKeyboardLayoutArgs>(request.args).is_err() {
                return Some(keyboard_configuration_argument_failure(request.id));
            }
            return Some(self.keyboard_configuration_snapshot_response(request.id));
        }
        if command == ControlCommand::KeyboardConfigurationSet {
            let args = match serde_json::from_value::<KeyboardConfigurationSetArgs>(request.args) {
                Ok(args) => args,
                Err(_) => return Some(keyboard_configuration_argument_failure(request.id)),
            };
            return self.queue_keyboard_configuration(token, request.id, args.into_config());
        }
        if matches!(
            command,
            ControlCommand::PresentationPolicyGet | ControlCommand::PresentationPolicySet
        ) {
            return Some(self.dispatch_presentation_policy_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayWhitepointGet | ControlCommand::DisplayWhitepointSet
        ) {
            return Some(self.dispatch_display_whitepoint_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayNightShiftGet | ControlCommand::DisplayNightShiftSet
        ) {
            return Some(self.dispatch_display_night_shift_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::DisplayVrrGet | ControlCommand::DisplayVrrSet
        ) {
            return Some(self.dispatch_display_vrr_command(command, request));
        }
        if matches!(
            command,
            ControlCommand::PresentationTraceStart | ControlCommand::PresentationTraceStop
        ) {
            return Some(self.dispatch_presentation_trace_command(command, request));
        }
        if command == ControlCommand::AnimationConfigurationGet {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "animation.config.get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(self.server.animation_control_snapshot()) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, "animation snapshot failed"),
                    ),
                },
            );
        }
        if command == ControlCommand::AnimationConfigurationSet {
            let args = match serde_json::from_value::<AnimationConfigurationSetArgs>(request.args) {
                Ok(args) => args,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid animation configuration",
                        ),
                    ));
                }
            };
            let document = oblivion_one::animation_control::AnimationConfigurationDocument {
                version: args.version,
                enabled: args.enabled,
                animate_maximized_window_open: args.animate_maximized_window_open,
                slide_wallpaper: args.slide_wallpaper,
                click_wallpaper_reveals_desktop: args.click_wallpaper_reveals_desktop,
                follow_moved_window: args.follow_moved_window,
                window_slide_back: args.window_slide_back,
                fullscreen_workspace: args.fullscreen_workspace,
                preset: args.preset,
                speed: args.speed,
                overrides: args.overrides,
                slot_speeds: args.slot_speeds,
            };
            let configuration =
                match oblivion_one::animation_control::AnimationConfiguration::from_document(
                    document,
                ) {
                    Ok(configuration) => configuration,
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "invalid animation configuration",
                            )
                            .with_detail(error.to_string()),
                        ));
                    }
                };
            return Some(
                match self.server.set_animation_configuration(configuration) {
                    Ok(snapshot) => match serde_json::to_value(snapshot) {
                        Ok(result) => ControlResponse::success(request.id, result),
                        Err(_) => ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "animation snapshot failed",
                            ),
                        ),
                    },
                    Err(error) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "animation configuration was not saved",
                        )
                        .with_detail(error.to_string()),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::WindowShadowGet | ControlCommand::WindowShadowSet
        ) {
            use oblivion_one::window_shadows::{
                WindowShadowSetError, set_window_shadow_configuration, window_shadow_snapshot,
            };

            let result = if command == ControlCommand::WindowShadowGet {
                serde_json::from_value::<EmptyCursorArgs>(request.args)
                    .map(|_| window_shadow_snapshot())
                    .map_err(|_| WindowShadowSetError::Invalid)
            } else {
                serde_json::from_value(request.args)
                    .map_err(|_| WindowShadowSetError::Invalid)
                    .and_then(set_window_shadow_configuration)
                    .inspect(|_| self.queued_redraw_requested = true)
            };
            return Some(match result {
                Ok(snapshot) => ControlResponse::success(request.id, serde_json::json!(snapshot)),
                Err(error) => {
                    let error = match error {
                        WindowShadowSetError::Invalid => ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid window shadow configuration",
                        ),
                        WindowShadowSetError::Locked => ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "window shadows are disabled by the environment",
                        ),
                        WindowShadowSetError::Persistence(error) => ControlError::new(
                            ControlErrorCode::Internal,
                            "could not save window shadow configuration",
                        )
                        .with_detail(format!("{error:?}")),
                    };
                    ControlResponse::failure(request.id, error)
                }
            });
        }
        if command == ControlCommand::MaterialConfigurationGet {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material.config.get takes no arguments",
                    ),
                ));
            }
            return Some(material_snapshot_response(
                request.id,
                self.server.material_snapshot(),
            ));
        }
        if command == ControlCommand::MaterialConfigurationSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material::MaterialConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material configuration",
                        ),
                    ));
                }
            };
            if self.pending_worker_effect_reload.is_some() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "trusted effect registry reload is in flight",
                    )
                    .with_detail("effect_reload_busy"),
                ));
            }
            match self.server.set_material_configuration(configuration) {
                Ok(snapshot) => {
                    let generation = self.server.trusted_effect_registry().current();
                    self.head
                        .scanout
                        .publish_material_effect_generation(&generation);
                    self.queued_redraw_requested = true;
                    return Some(material_snapshot_response(request.id, snapshot));
                }
                Err(error) => return Some(material_set_failure_response(request.id, error)),
            }
        }
        if matches!(
            command,
            ControlCommand::MaterialProgramCatalogGet | ControlCommand::MaterialProgramGet
        ) {
            if !material_program_get_args_are_empty(request.args) {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material program get commands take no arguments",
                    ),
                ));
            }
            return Some(if command == ControlCommand::MaterialProgramCatalogGet {
                material_program_catalog_response(
                    request.id,
                    self.server.material_program_catalog_snapshot(),
                )
            } else {
                material_program_selection_response(
                    request.id,
                    self.server.material_program_selection_snapshot(),
                )
            });
        }
        if command == ControlCommand::MaterialProgramStateGet {
            if !material_program_get_args_are_empty(request.args) {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "material.program.state.get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(self.server.material_program_state_snapshot()) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "material program state snapshot failed",
                        ),
                    ),
                },
            );
        }
        if command == ControlCommand::MaterialProgramDescribe {
            let arguments = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramNameArguments,
            >(request.args)
            {
                Ok(arguments) => arguments,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program description arguments",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .material_program_description_snapshot(&arguments.name)
                {
                    Ok(snapshot) => match serde_json::to_value(snapshot) {
                        Ok(result) => ControlResponse::success(request.id, result),
                        Err(_) => ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "material program description failed",
                            ),
                        ),
                    },
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "material program is invalid or unavailable",
                        ),
                    ),
                },
            );
        }
        if command == ControlCommand::MaterialProgramSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program configuration",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .set_material_program_configuration(configuration)
                {
                    Ok(update) => {
                        if update.changed {
                            self.queued_redraw_requested = true;
                        }
                        material_program_selection_response(request.id, update.snapshot)
                    }
                    Err(error) => material_program_set_failure_response(request.id, error),
                },
            );
        }
        if command == ControlCommand::MaterialProgramParametersSet {
            let configuration = match serde_json::from_value::<
                oblivion_one::material_program::MaterialProgramParameterConfiguration,
            >(request.args)
            {
                Ok(configuration) => configuration,
                Err(_) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "invalid material program parameter configuration",
                        ),
                    ));
                }
            };
            return Some(
                match self
                    .server
                    .set_material_program_parameter_configuration(configuration)
                {
                    Ok(update) => {
                        if update.changed {
                            self.queued_redraw_requested = true;
                        }
                        match serde_json::to_value(update.snapshot) {
                            Ok(result) => ControlResponse::success(request.id, result),
                            Err(_) => ControlResponse::failure(
                                request.id,
                                ControlError::new(
                                    ControlErrorCode::Internal,
                                    "material program parameter snapshot failed",
                                ),
                            ),
                        }
                    }
                    Err(error) => {
                        material_program_parameter_set_failure_response(request.id, error)
                    }
                },
            );
        }
        if command == ControlCommand::EffectsPlannerSet {
            let policy = serde_json::from_value::<EffectsPlannerArgs>(request.args)
                .ok()
                .map(|args| {
                    oblivion_one::effects::parse_effect_demand_planner_policy(Some(&args.planner))
                })
                .filter(|parsed| !parsed.unknown_value);
            let Some(parsed) = policy else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects planner must be legacy or regional",
                    ),
                ));
            };
            oblivion_one::effects::set_effect_demand_planner_policy(parsed.policy);
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({"planner": parsed.policy.as_str()}),
            ));
        }
        if command == ControlCommand::EffectsPasses {
            let Ok(args) = serde_json::from_value::<EffectsPassesArgs>(request.args) else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects passes takes an optional passes number (0 = default)",
                    ),
                ));
            };
            if let Some(passes) = args.passes {
                if self.pending_worker_effect_reload.is_some() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "trusted effect registry reload is in flight",
                        )
                        .with_detail("effect_reload_busy"),
                    ));
                }
                // The depth is a material override: persist it and republish
                // the material so the builtin program is rebuilt at the new depth.
                let mut configuration = self.server.material_snapshot().configuration;
                configuration.overrides.blur_passes = (passes != 0).then_some(passes);
                match self.server.set_material_configuration(configuration) {
                    Ok(_) => {
                        let generation = self.server.trusted_effect_registry().current();
                        self.head
                            .scanout
                            .publish_material_effect_generation(&generation);
                        self.queued_redraw_requested = true;
                    }
                    Err(error) => {
                        return Some(material_set_failure_response(request.id, error));
                    }
                }
            }
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({
                    "passes": self.server.material_snapshot().effective.blur_passes,
                    "defaultPasses": oblivion_one::effects::BUILTIN_MATERIAL_BLUR_PASSES,
                }),
            ));
        }
        #[cfg(feature = "wallpaper-runtime")]
        if command == ControlCommand::WallpaperColorSet {
            let Ok(value) = serde_json::from_value::<crate::egl_renderer::wallpaper_color::Adjustment>(request.args) else {
                return Some(ControlResponse::failure(request.id,ControlError::new(ControlErrorCode::InvalidArgument,"Invalid wallpaper color adjustment")));
            };
            if !value.valid() {
                return Some(ControlResponse::failure(request.id,ControlError::new(ControlErrorCode::InvalidArgument,"Wallpaper color adjustment out of range")));
            }
            if crate::egl_renderer::wallpaper_color::set(value) {
                self.queued_redraw_requested = true;
            }
            return Some(ControlResponse::success(request.id,serde_json::json!(value)));
        }
        if command == ControlCommand::WallframeSnapshot {
            if let Ok(args) = serde_json::from_value::<WallframeSnapshotArgs>(request.args.clone()) {
                if args.preview {
                    let path = std::path::PathBuf::from(args.path);
                    if !crate::egl_renderer::wallpaper::preview::valid_path(&path) {
                        return Some(ControlResponse::failure(request.id, ControlError::new(ControlErrorCode::InvalidArgument, "Preview requires a private runtime BMP path")));
                    }
                    let active = crate::egl_renderer::wallpaper::preview::request(path.clone(), args.stop);
                    self.queued_redraw_requested = true;
                    return Some(ControlResponse::success(request.id, serde_json::json!({"active":active,"path":path.to_string_lossy()})));
                }
            }
            let path = serde_json::from_value::<WallframeSnapshotArgs>(request.args)
                .ok()
                .map(|args| std::path::PathBuf::from(args.path))
                .filter(|path| {
                    path.is_absolute()
                        && path.extension().is_some_and(|ext| ext == "png")
                        && path.parent().is_some_and(std::path::Path::is_dir)
                });
            let Some(path) = path else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "wallframe snapshot takes an absolute .png path in an existing directory",
                    ),
                ));
            };
            let active = crate::egl_renderer::wallpaper::request_snapshot(path.clone());
            self.queued_redraw_requested = true;
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({ "active": active, "path": path.to_string_lossy() }),
            ));
        }
        if command == ControlCommand::EffectsRetained {
            let Ok(args) = serde_json::from_value::<EffectsRetainedArgs>(request.args) else {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects retained takes an optional enabled boolean",
                    ),
                ));
            };
            if let Some(enabled) = args.enabled {
                crate::egl_renderer::set_retained_effect_outputs_enabled(enabled);
            }
            if let Some(frames) = args.trace {
                crate::egl_renderer::set_scene_trace_probe(args.probe);
                crate::egl_renderer::set_scene_trace_probe_size(args.probe_size);
                crate::egl_renderer::set_exec_trace_requested(args.exec.unwrap_or(false));
                crate::egl_renderer::set_scene_trace_frames(frames);
            }
            if let Some(full) = args.full_repaint {
                crate::egl_renderer::set_force_full_repaint(full);
            }
            if let Some(enabled) = args.checkpoint {
                crate::egl_renderer::set_checkpoint_cache_enabled(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(enabled) = args.fusion {
                crate::egl_renderer::set_terminal_fusion_allowed(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(enabled) = args.coverage {
                crate::egl_renderer::set_effect_coverage_enabled(enabled);
                self.queued_redraw_requested = true;
            }
            if let Some(shared) = args.shared {
                crate::egl_renderer::set_shared_backdrops_enabled(shared);
                self.queued_redraw_requested = true;
            }
            if let Some(early) = args.early_release {
                crate::egl_renderer::set_dmabuf_release_at_last_use(early);
            }
            let (enabled, graphs, hits, candidates) =
                crate::egl_renderer::retained_effect_output_counters();
            return Some(ControlResponse::success(
                request.id,
                serde_json::json!({
                    "enabled": enabled,
                    "graphs": graphs,
                    "hits": hits,
                    "candidates": candidates,
                    "passCounters": crate::egl_renderer::effect_pass_counters_json(),
                }),
            ));
        }
        if command == ControlCommand::EffectsReload {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "effects reload takes no arguments",
                    ),
                ));
            }
            if self.head.scanout.render_worker_active() {
                if self.head.render_worker_admission_stopped
                    || !super::render_worker::effect_reload_admission_available(
                        true,
                        self.head.scanout.render_worker_busy(),
                        self.pending_worker_effect_reload.is_some(),
                    )
                {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "render worker is busy; effect reload was not admitted",
                        )
                        .with_detail("effect_reload_busy"),
                    ));
                }
                let job_id = match super::render_worker::next_render_worker_job_id() {
                    Ok(job_id) => job_id,
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        ));
                    }
                };
                let previous_generation = self.server.trusted_effect_registry().current();
                match self
                    .head
                    .scanout
                    .dispatch_render_worker_effect_reload(job_id, previous_generation)
                {
                    Ok(Some(control_epoch)) => {
                        self.pending_worker_effect_reload =
                            Some(super::render_worker::PendingWorkerEffectReload {
                                job_id,
                                control_epoch,
                                token,
                                request_id: request.id,
                            });
                        return None;
                    }
                    Ok(None) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::Internal,
                                "render worker rejected effect reload admission",
                            )
                            .with_detail("effect_reload_busy"),
                        ));
                    }
                    Err(error) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(ControlErrorCode::Internal, error.to_string()),
                        ));
                    }
                }
            }
            let snapshot = match super::reload_trusted_effects_from_disk(
                &mut self.head.scanout,
                &mut self.server,
            ) {
                Ok(Some(snapshot)) => {
                    super::request_trusted_effect_reload_redraw(&mut self.queued_redraw_requested);
                    snapshot
                }
                Ok(None) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "trusted effects manifest is not present",
                        ),
                    ));
                }
                Err(error) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
            };
            return Some(
                match serde_json::to_value::<TrustedEffectsReloadSnapshot>(snapshot) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::Internal,
                            "effect reload snapshot failed",
                        ),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::CornersGet | ControlCommand::CornersSet
        ) {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct CornersSetArgs {
                radius: f32,
            }
            if command == ControlCommand::CornersSet {
                let args = match serde_json::from_value::<CornersSetArgs>(request.args) {
                    Ok(args) if args.radius.is_finite() && args.radius >= 0.0 => args,
                    _ => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "corners set requires a non-negative finite radius",
                            ),
                        ));
                    }
                };
                let radius = self.server.set_window_corner_radius(args.radius);
                let mut config = oblivion_one::window_corners::WindowCornerConfig::default();
                config.radius = radius;
                if let Err(error) = config.save() {
                    eprintln!("oblivion-one compositor: {error}");
                }
                self.queued_redraw_requested = true;
            } else if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "corners get takes no arguments",
                    ),
                ));
            }
            return Some(
                match serde_json::to_value(oblivion_one::control_snapshots::WindowCornersSnapshot {
                    radius: self.server.window_corner_radius(),
                    max_radius: oblivion_one::window_corners::MAX_WINDOW_CORNER_RADIUS,
                }) {
                    Ok(result) => ControlResponse::success(request.id, result),
                    Err(_) => ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, "corner snapshot failed"),
                    ),
                },
            );
        }
        if matches!(
            command,
            ControlCommand::BlurStatus | ControlCommand::BlurReload
        ) {
            if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "blur command takes no arguments",
                    ),
                ));
            }
            let snapshot = if command == ControlCommand::BlurStatus {
                Ok(self.server.blur_policy_snapshot())
            } else {
                self.server.reload_blur_policy()
            };
            let snapshot = match snapshot {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
            };
            if command == ControlCommand::BlurReload {
                self.queued_redraw_requested = true;
            }
            return Some(match serde_json::to_value(snapshot) {
                Ok(result) => ControlResponse::success(request.id, result),
                Err(_) => ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "blur policy snapshot failed"),
                ),
            });
        }
        let result = match command {
            ControlCommand::Version => serde_json::to_value(VersionSnapshot {
                protocol_version: oblivion_one::control::CONTROL_VERSION,
                compositor_name: "Typhon".to_string(),
                compositor_version: env!("CARGO_PKG_VERSION").to_string(),
                git_commit: option_env!("GIT_COMMIT").map(str::to_string),
                build_profile: if cfg!(debug_assertions) {
                    "debug".to_string()
                } else {
                    "release".to_string()
                },
                rustc_version: option_env!("RUSTC_VERSION").map(str::to_string),
            }),
            ControlCommand::Status => {
                let (_, mapped, minimized) = self.server.control_window_counts();
                serde_json::to_value(StatusSnapshot {
                    instance: self.server.socket_name().to_string(),
                    wayland_display: self.server.socket_name().to_string(),
                    uptime_ms: self
                        .started_at
                        .elapsed()
                        .as_millis()
                        .min(u128::from(u64::MAX)) as u64,
                    session_state: self.session.control_state(),
                    shutdown_state: self.shutdown.state().as_str().to_string(),
                    output_count: if self.head.scanout_destroyed { 0 } else { 1 },
                    mapped_window_count: mapped,
                    minimized_window_count: minimized,
                    active_window: self
                        .server
                        .control_active_window_snapshot()
                        .map(|window| window.id),
                    xwayland: XwaylandStatusSnapshot {
                        configured: !matches!(
                            self.xwayland.state_kind(),
                            oblivion_one::xwayland::XwaylandStateKind::Disabled
                        ),
                        state: self.xwayland.state_kind().as_str().to_string(),
                        generation: self
                            .xwayland
                            .generation()
                            .map(|generation| generation.get()),
                    },
                    control: ControlStatusSnapshot {
                        endpoint_active: !self.shutdown.is_complete(),
                        client_count: u32::try_from(self.control_server.client_count())
                            .unwrap_or(u32::MAX),
                        accepted: self.control_server.counters().accepted,
                    },
                    controllers: self.controller_observer_snapshot(),
                })
            }
            ControlCommand::Performance => serde_json::to_value(self.performance_snapshot()),
            ControlCommand::Doctor => {
                let output_available = !self.head.scanout_destroyed;
                let session_severity = self.session.doctor_severity();
                let direct_state = self.direct_scanout_state();
                // Scene analysis is intentionally a doctor-only snapshot, not frame-loop state.
                let direct_scene_analysis = self.server.direct_scanout_scene_analysis();
                let semantic_solitary_fullscreen = direct_scene_analysis
                    .candidate
                    .as_ref()
                    .is_some_and(|candidate| {
                        self.server
                            .direct_scanout_solitary_fullscreen(candidate.root_surface_id)
                    });
                let visible_above = self.server.direct_scanout_layer_shell_doctor_details(
                    &direct_scene_analysis.coverage.visible_content_above,
                );
                let effects = self
                    .server
                    .direct_scanout_effect_doctor_details(&direct_scene_analysis);
                let scanout_capabilities = self.head.scanout.dmabuf_scanout_capabilities();
                let direct_scene = DirectScanoutDoctorScene::from_analysis(
                    &direct_scene_analysis,
                    semantic_solitary_fullscreen,
                    scanout_capabilities.as_ref(),
                    visible_above,
                    &effects,
                );
                let direct_runtime = DirectScanoutDoctorRuntime {
                    direct_pending: self.head.scanout.direct_scanout_pending(),
                    direct_inhibited: self.head.scanout.direct_scanout_inhibited(),
                    worker_transport: self.head.kms_commit_worker_transport.as_str(),
                    worker_running: self
                        .head
                        .kms_commit_worker
                        .as_ref()
                        .is_some_and(|worker| worker.fatal_reason().is_none()),
                    atomic_commit_pending: self.head.atomic_commit_arbiter.atomic_commit_pending(),
                    ready_frame_queued: self.head.scanout.ready_frame_queued(),
                    output_render_in_progress: self.head.scanout.output_render_in_progress(),
                    pending_interactive_visual_work: self
                        .server
                        .has_pending_interactive_visual_work(),
                    session_active: self.session.permits_output(),
                };
                let direct_counters = self.head.scanout.direct_scanout_counters();
                let direct_detail = format_direct_scanout_doctor_detail(
                    &direct_scene,
                    direct_state,
                    direct_runtime,
                    direct_counters.as_ref(),
                );
                let source_surface_id = direct_scene.scanout_source;
                let source_fourcc = direct_scene
                    .scanout_format
                    .as_ref()
                    .map(|format| format.fourcc);
                let feedback_doctor = self
                    .server
                    .dmabuf_feedback_doctor_state(source_surface_id, source_fourcc);
                let direct_detail = format!(
                    "{direct_detail} dmabuf_kms_preferred_requested={} dmabuf_kms_preferred_effective={} dmabuf_renderer_pairs_raw={} dmabuf_kms_presentable_pairs={} dmabuf_renderer_pairs_advertised={} dmabuf_renderer_pairs_removed={} surface_feedback_hint_active={} surface_feedback_hint_surface={} surface_feedback_updates={} surface_feedback_duplicate_suppressed={} surface_feedback_live_resources={} surface_feedback_snapshot_variants={} surface_feedback_snapshots_consistent={} scanout_capability_pair_count={} scanout_capability_source_format={} surface_feedback_scanout_pair_count={} surface_feedback_source_format={} surface_feedback_fallback_pair_count={} surface_feedback_fallback_source_format={}",
                    feedback_doctor.dmabuf_kms_preferred_requested,
                    feedback_doctor.dmabuf_kms_preferred_effective,
                    feedback_doctor.dmabuf_renderer_pairs_raw,
                    feedback_doctor.dmabuf_kms_presentable_pairs,
                    feedback_doctor.dmabuf_renderer_pairs_advertised,
                    feedback_doctor.dmabuf_renderer_pairs_removed,
                    feedback_doctor.hint_active,
                    feedback_doctor
                        .hint_surface
                        .map_or_else(|| "none".to_string(), |surface| surface.to_string()),
                    feedback_doctor.updates,
                    feedback_doctor.duplicate_suppressed,
                    feedback_doctor.live_resources,
                    feedback_doctor.snapshot_variants,
                    feedback_doctor.snapshots_consistent,
                    feedback_doctor.scanout_capability_pair_count,
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        Some(&feedback_doctor.scanout_capability_source_modifiers),
                    ),
                    feedback_doctor
                        .advertised_scanout_pair_count
                        .map_or_else(|| "none".to_string(), |count| count.to_string()),
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        feedback_doctor.advertised_source_modifiers.as_deref(),
                    ),
                    feedback_doctor
                        .advertised_fallback_pair_count
                        .map_or_else(|| "none".to_string(), |count| count.to_string()),
                    format_dmabuf_feedback_source_format(
                        source_fourcc,
                        feedback_doctor
                            .advertised_fallback_source_modifiers
                            .as_deref(),
                    ),
                );
                let dmem_snapshot = self.dmem_foreground.snapshot();
                let app_scope_snapshot = oblivion_one::application_scope::snapshot();
                let mut checks = vec![
                    doctor_check(
                        "control.endpoint",
                        DoctorSeverity::Ok,
                        "secure endpoint active",
                    ),
                    doctor_check(
                        "session.state",
                        session_severity,
                        format!("session {}", self.session.state_name()),
                    ),
                    doctor_check(
                        "output.available",
                        if output_available {
                            DoctorSeverity::Ok
                        } else {
                            DoctorSeverity::Error
                        },
                        if output_available {
                            "active output available"
                        } else {
                            "no active output"
                        },
                    ),
                    doctor_check(
                        "kms.backend",
                        DoctorSeverity::Ok,
                        self.head.kms_backend.effective_kind().as_str(),
                    ),
                    doctor_check(
                        "renderer.backend",
                        DoctorSeverity::Ok,
                        self.head.scanout.kind().as_str(),
                    ),
                    doctor_check(
                        "output.mode",
                        if output_available {
                            DoctorSeverity::Ok
                        } else {
                            DoctorSeverity::Error
                        },
                        self.head.mode_label.clone(),
                    ),
                    doctor_check(
                        "cursor.backend",
                        DoctorSeverity::Ok,
                        self.head.cursor_render_mode.as_str(),
                    ),
                    doctor_check(
                        "cursor.configuration",
                        self.cursor_configuration_doctor_severity(),
                        format!(
                            "desired={}@{} active={}@{} source={} persistence={} asset={}",
                            self.cursor_manager.desired_configuration().theme,
                            self.cursor_manager.desired_configuration().size_px,
                            self.cursor_manager.active_configuration().theme,
                            self.cursor_manager.active_configuration().size_px,
                            self.cursor_manager.source().as_str(),
                            self.cursor_manager.persistence().as_str(),
                            self.cursor_manager.asset_source().as_str(),
                        ),
                    ),
                    doctor_check(
                        "xwayland.state",
                        match self.xwayland.state_kind() {
                            oblivion_one::xwayland::XwaylandStateKind::Failed => {
                                DoctorSeverity::Warning
                            }
                            oblivion_one::xwayland::XwaylandStateKind::Disabled => {
                                DoctorSeverity::Ok
                            }
                            _ => DoctorSeverity::Ok,
                        },
                        format!("XWayland {}", self.xwayland.state_kind().as_str()),
                    ),
                    doctor_check_with_detail(
                        "dmem_foreground.state",
                        dmem_snapshot.doctor_severity(),
                        format!("dmem foreground policy={}", dmem_snapshot.policy.as_str()),
                        dmem_snapshot.detail(),
                    ),
                    doctor_check_with_detail(
                        "app_scopes.state",
                        app_scope_snapshot.doctor_severity(),
                        format!(
                            "application scopes policy={}",
                            app_scope_snapshot.policy.as_str()
                        ),
                        app_scope_snapshot.detail(),
                    ),
                    doctor_check(
                        "shutdown.state",
                        if self.shutdown.is_complete() {
                            DoctorSeverity::Warning
                        } else {
                            DoctorSeverity::Ok
                        },
                        self.shutdown.state().as_str(),
                    ),
                    doctor_check(
                        "kms_worker.state",
                        kms_worker_doctor_severity(
                            self.head.kms_commit_worker_policy,
                            self.head.kms_commit_worker_transport,
                            self.head.kms_commit_worker_startup,
                            self.head.kms_commit_worker.is_some(),
                        ),
                        format!(
                            "policy={} transport={} startup={}",
                            self.head.kms_commit_worker_policy.as_str(),
                            self.head.kms_commit_worker_transport.as_str(),
                            self.head.kms_commit_worker_startup.as_str()
                        ),
                    ),
                    doctor_check_with_detail(
                        "direct_scanout.state",
                        direct_scanout_doctor_severity(
                            self.direct_scanout_preference.enabled(),
                            direct_state,
                        ),
                        format!(
                            "policy={} runtime_state={}",
                            self.direct_scanout_preference.as_str(),
                            direct_state.as_str()
                        ),
                        direct_detail,
                    ),
                    doctor_check(
                        "triple_buffering.state",
                        oblivion_one::native::adaptive_buffering::triple_buffering_doctor_severity(
                            self.head.triple_buffer_policy,
                            self.head.adaptive_buffering.mode(),
                            self.head
                                .adaptive_buffering
                                .force_unavailable_blocker()
                                .is_some(),
                        ),
                        format!(
                            "policy={} mode={}",
                            self.head.triple_buffer_policy.as_str(),
                            self.head.adaptive_buffering.mode().as_str()
                        ),
                    ),
                    doctor_check(
                        "vrr.state",
                        vrr_doctor_severity(
                            self.vrr_policy,
                            self.head.kms_backend.atomic_vrr_capable(),
                        ),
                        format!(
                            "policy={} atomic_capable={}",
                            self.vrr_policy.as_str(),
                            self.head.kms_backend.atomic_vrr_capable()
                        ),
                    ),
                ];
                checks.extend(
                    oblivion_one::native::scheduling_qos::diagnostic_snapshots()
                        .into_iter()
                        .map(|snapshot| {
                            let severity = if snapshot.degradation_reason.is_some() {
                                DoctorSeverity::Warning
                            } else {
                                DoctorSeverity::Ok
                            };
                            doctor_check_with_detail(
                                &format!("scheduling_qos.{}", snapshot.role.as_str()),
                                severity,
                                format!(
                                    "role={} tid={} effective={}",
                                    snapshot.role.as_str(),
                                    snapshot.tid,
                                    snapshot.effective_class.as_str()
                                ),
                                snapshot.detail(),
                            )
                        }),
                );
                serde_json::to_value(DoctorSnapshot {
                    healthy: checks
                        .iter()
                        .all(|check| matches!(check.severity, DoctorSeverity::Ok)),
                    checks,
                })
            }
            ControlCommand::Outputs => serde_json::to_value(self.control_output_list_snapshot()),
            ControlCommand::Windows => self
                .server
                .control_window_list_snapshot()
                .and_then(serde_json::to_value),
            ControlCommand::ActiveWindow => serde_json::to_value(ActiveWindowSnapshot {
                window: self.server.control_active_window_snapshot(),
            }),
            ControlCommand::CursorGet => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    self.cursor_manager.note_validation_failure();
                    return Some(cursor_argument_failure(request.id));
                }
                self.cursor_manager.note_get();
                serde_json::to_value(self.cursor_snapshot())
            }
            ControlCommand::CursorSetTheme => {
                let args = match serde_json::from_value::<CursorThemeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self.cursor_manager.configuration_for_theme(&args.theme) {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Theme,
                    },
                );
            }
            ControlCommand::CursorSetSize => {
                let args = match serde_json::from_value::<CursorSizeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self.cursor_manager.configuration_for_size(args.size_px) {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Size,
                    },
                );
            }
            ControlCommand::CursorSet => {
                let args = match serde_json::from_value::<CursorSetArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        self.cursor_manager.note_validation_failure();
                        return Some(cursor_argument_failure(request.id));
                    }
                };
                let configuration = match self
                    .cursor_manager
                    .configuration_for_values(&args.theme, args.size_px)
                {
                    Ok(configuration) => configuration,
                    Err(error) => return Some(cursor_failure(request.id, error)),
                };
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Apply {
                        job_id: CursorJobId(0),
                        configuration,
                        persist: true,
                        kind: CursorMutationKind::Combined,
                    },
                );
            }
            ControlCommand::CursorReload => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    self.cursor_manager.note_validation_failure();
                    return Some(cursor_argument_failure(request.id));
                }
                return self.queue_cursor_operation(
                    token,
                    request.id,
                    CursorIoOperation::Reload {
                        job_id: CursorJobId(0),
                    },
                );
            }
            ControlCommand::DecorationStatus => {
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            ControlCommand::DecorationList => {
                let (selected_theme, ..) = self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeListSnapshot {
                    themes: self.server.decoration_theme_list(),
                    selected_theme,
                })
            }
            ControlCommand::DecorationSetTheme => {
                let args = match serde_json::from_value::<DecorationThemeArgs>(request.args) {
                    Ok(args) => args,
                    Err(_) => {
                        return Some(ControlResponse::failure(
                            request.id,
                            ControlError::new(
                                ControlErrorCode::InvalidArgument,
                                "decoration set-theme requires a theme",
                            ),
                        ));
                    }
                };
                if let Err(error) = self.server.set_decoration_theme(&args.theme) {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::InvalidArgument, error),
                    ));
                }
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            ControlCommand::DecorationReload => {
                if serde_json::from_value::<EmptyCursorArgs>(request.args).is_err() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(
                            ControlErrorCode::InvalidArgument,
                            "decoration reload takes no arguments",
                        ),
                    ));
                }
                if let Err(error) = self.server.reload_decoration_theme() {
                    return Some(ControlResponse::failure(
                        request.id,
                        ControlError::new(ControlErrorCode::Internal, error),
                    ));
                }
                let (selected_theme, active_theme, schema_version, generation, source, last_error) =
                    self.server.decoration_theme_status();
                serde_json::to_value(DecorationThemeSnapshot {
                    selected_theme,
                    active_theme,
                    schema_version,
                    generation,
                    source,
                    last_error,
                })
            }
            _ => {
                return Some(ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidCommand,
                        "command is not available in M3",
                    ),
                ));
            }
        };
        match result {
            Ok(result) => Some(ControlResponse::success(request.id, result)),
            Err(_) => Some(ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "control snapshot failed"),
            )),
        }
    }

    fn queue_cursor_operation(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        operation: CursorIoOperation,
    ) -> Option<ControlResponse> {
        if self.pending_cursor_job.is_some() {
            self.cursor_manager.note_cursor_job_busy();
            return Some(cursor_failure(
                request_id,
                oblivion_one::cursor_manager::CursorManagerError::ResourceBusy,
            ));
        }
        if let CursorIoOperation::Apply { configuration, .. } = &operation
            && self.cursor_manager.is_no_op(configuration)
        {
            self.cursor_manager.note_no_op();
            return Some(cursor_snapshot_response(self, request_id));
        }
        if let Err(error) = self.cursor_manager.ensure_mutation_capacity() {
            self.cursor_manager.note_cursor_job_busy();
            return Some(cursor_failure(request_id, error));
        }
        let Some(worker) = self.cursor_io_worker.as_ref() else {
            self.cursor_manager.note_worker_unavailable();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            ));
        };
        if !worker.is_available() {
            self.cursor_manager.note_worker_unavailable();
            return Some(ControlResponse::failure(
                request_id,
                ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                    .with_detail("cursor_io_unavailable"),
            ));
        }
        let job_id = CursorJobId(self.next_cursor_job_id.max(1));
        self.next_cursor_job_id = self.next_cursor_job_id.saturating_add(1).max(1);
        let operation = match operation {
            CursorIoOperation::Apply {
                configuration,
                persist,
                kind,
                ..
            } => CursorIoOperation::Apply {
                job_id,
                configuration,
                persist,
                kind,
            },
            CursorIoOperation::Reload { .. } => CursorIoOperation::Reload { job_id },
        };
        self.pending_cursor_job = Some(PendingCursorJob {
            token,
            request_id,
            job_id,
        });
        match worker.submit(operation) {
            Ok(()) => {
                self.cursor_manager.note_cursor_job_submitted();
                None
            }
            Err(CursorIoSubmitError::Busy) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_cursor_job_busy();
                Some(cursor_failure(
                    request_id,
                    oblivion_one::cursor_manager::CursorManagerError::ResourceBusy,
                ))
            }
            Err(CursorIoSubmitError::Closed) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_worker_unavailable();
                Some(ControlResponse::failure(
                    request_id,
                    ControlError::new(ControlErrorCode::Internal, "cursor I/O worker closed")
                        .with_detail("cursor_io_unavailable"),
                ))
            }
            Err(CursorIoSubmitError::Unavailable) => {
                self.pending_cursor_job = None;
                self.cursor_manager.note_worker_unavailable();
                Some(ControlResponse::failure(
                    request_id,
                    ControlError::new(ControlErrorCode::Internal, "cursor I/O worker unavailable")
                        .with_detail("cursor_io_unavailable"),
                ))
            }
        }
    }

    fn cursor_snapshot(&self) -> oblivion_one::control_snapshots::CursorSnapshot {
        self.cursor_manager.snapshot(self.cursor_backend_snapshot())
    }

    fn cursor_backend_snapshot(&self) -> oblivion_one::control_snapshots::CursorBackendSnapshot {
        if self.head.scanout_destroyed {
            oblivion_one::control_snapshots::CursorBackendSnapshot::Unavailable
        } else if !resolve_native_cursor_for_server(&self.server, &self.input_state).visible {
            oblivion_one::control_snapshots::CursorBackendSnapshot::Hidden
        } else {
            match self.head.cursor_render_mode {
                NativeCursorRenderMode::Hardware => {
                    oblivion_one::control_snapshots::CursorBackendSnapshot::Hardware
                }
                NativeCursorRenderMode::Software | NativeCursorRenderMode::SoftwareClient => {
                    oblivion_one::control_snapshots::CursorBackendSnapshot::Software
                }
            }
        }
    }

    fn cursor_configuration_doctor_severity(&self) -> DoctorSeverity {
        cursor_configuration_doctor_severity(
            !self.head.scanout_destroyed,
            true,
            true,
            self.cursor_manager.active_configuration()
                == self.cursor_manager.desired_configuration(),
            self.cursor_manager.persistence(),
            self.cursor_manager.asset_source(),
        )
    }

    fn publish_cursor_change(&mut self, change: oblivion_one::cursor_manager::CursorChange) {
        if !change.published {
            return;
        }
        let base =
            super::presentation_cursor::active_cursor_image(&self.server, &mut self.cursor_manager);
        self.cursor_image = self
            .cursor_manager
            .animated_frame(base, std::time::Instant::now());
        self.frame_renderer
            .set_cursor_image(self.cursor_image.clone());
        self.head
            .scanout
            .set_cursor_image(self.cursor_image.clone());
        oblivion_one::cursor_theme::install_shared_compositor_cursor(self.cursor_image.clone());
        self.queued_redraw_requested = true;
    }

    #[allow(unused_variables)]
    pub(super) fn dispatch_wayland_and_input(
        &mut self,
        cycle: &mut NativeCycleState,
        service_input: bool,
        service_hardware_input: bool,
        service_keyboard_repeat: bool,
        service_hot_corner: bool,
        dispatch_wayland: bool,
    ) -> NativeResult<NativeWaylandInputDispatchOutcome> {
        let mut service_input = service_input
            || service_hardware_input
            || service_keyboard_repeat
            || service_hot_corner;
        let mut service_hardware_input = service_hardware_input;
        let keyboard_repeat_generation = self.input_state.keyboard_repeat_generation();
        let xwayland_app_environment = self.xwayland.normal_app_environment();
        let perf = self.perf;
        let Self {
            server,
            head:
                OutputHead {
                    kms_backend,
                    output_id,
                    target,
                    mode_label,
                    output_epoch,
                    scanout,
                    cursor_render_mode,
                    atomic_cursor,
                    legacy_cursor,
                    kms_commit_worker,
                    cursor_output_arbitration,
                    frame_scheduler,
                    output_refresh_rate,
                    presentation_timing,
                    cursor_timing,
                    presentation_deadline,
                    scheduled_presentation_target,
                    render_journal,
                    scene_history: _,
                    frame_index,
                    mismatched_pageflip_events,
                    stale_pageflip_events,
                    presentation_cadence: _,
                    last_acquire_ready_at_ns,
                    ..
                },
            perf: _,
            kms,
            drm_timestamp_clock,
            presentation_clock,
            frame_renderer,
            input_state,
            cursor_preference,
            cursor_scheduling_policy,
            input_devices,
            input_batch,
            input_epoch,
            acquire_notifier,
            acquire_watches,
            parked_acquire_watches: _,
            event_loop,
            system_action_transport,
            drm_reactor_token: _,
            effective_app_gpu_policy,
            queued_redraw_requested,
            known_toplevels,
            pending_launches,
            resize_perf,
            pointer_constraint_backend,
            process_supervisor,
            render_telemetry,
            pointer_timing,
            cursor_responsiveness,
            cursor_manager,
            #[cfg(test)]
            native_io_recorder,
            shutdown: _,
            session: _,
            ..
        } = self;
        let present_us = 0;
        let pageflip_pending_at_tick = scanout.page_flip_pending();
        let mut accepted = 0;
        let mut tick_us = 0;
        let mut pacing_readiness_changed = false;
        let mut vt_switch_requested = None;
        let mut input_drain_us = 0;
        let mut raw_input_events = 0;
        let mut coalesced_input_events = 0;
        let mut input_event_timestamp_usec = None;
        let timing_enabled = pointer_timing.enabled();
        let cursor_trace_enabled = cursor_responsiveness.enabled();
        let pending_constraint_requests_before_settlement =
            server.pointer_constraint_backend_request_count();
        native_pointer_debug_log_lazy(|| {
            format!(
                "pointer.constraint pending_before_settlement={} epoch_active={:?} backlog_pending={}",
                pending_constraint_requests_before_settlement,
                input_epoch.active_id(),
                input_epoch.backlog_pending(),
            )
        });
        let initial_settlement_timing_enabled = timing_enabled
            && input_epoch.constraint_settlement_allowed()
            && pending_constraint_requests_before_settlement > 0;
        let initial_settlement_start = initial_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        let initial_settlement = settle_native_pointer_constraint_backend_requests(
            input_epoch,
            server,
            pointer_constraint_backend,
            input_state,
            *cursor_render_mode,
            NativeInputConstraintSettlementPoint::BeforeInputEpoch,
            initial_settlement_timing_enabled,
        )?;
        let initial_settlement_end = initial_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        let mut redraw_requested = initial_settlement.redraw_requested;
        let initial_transition_evidence = initial_settlement.selected_transition;
        let mut routing_transition =
            initial_transition_evidence.map(|evidence| evidence.transition);
        if timing_enabled && let Some(evidence) = initial_transition_evidence {
            pointer_timing.record_routing_transition_committed_with_pre_read_timed(
                timing_transition(evidence.transition),
                capture_timing_point()?,
                NativePointerPreReadObservation {
                    constraint_settlement_start: initial_settlement_start,
                    constraint_settlement_end: initial_settlement_end,
                    constraint_activation_start: evidence.action_timing.activation_start,
                    constraint_activation_end: evidence.action_timing.activation_end,
                    wayland_flush_start: evidence.action_timing.wayland_flush_start,
                    wayland_flush_end: evidence.action_timing.wayland_flush_end,
                    constraint_region_resolution_duration_ns: evidence
                        .constraint_region_resolution_duration_ns,
                    constraint_region_resolution_thread_cpu_ns: evidence
                        .constraint_region_resolution_thread_cpu_ns,
                    transition_context: evidence.transition_context,
                    ..Default::default()
                },
            );
        }
        let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
        synchronize_cursor_state_for_server(server, atomic_cursor, legacy_cursor, input_state)?;
        if let Some(start_ns) = cursor_sync_start_at_ns {
            pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
        }
        let pre_read_probe_performed = dispatch_wayland && !service_hardware_input;
        let pre_read_probe_start = if pre_read_probe_performed && timing_enabled {
            Some(capture_timing_point()?)
        } else {
            None
        };
        // A Wayland-only wake owns a final semantic arbitration cut here.
        // Query the backend's exact input registrations rather than the
        // bounded global reactor snapshot, which may omit a ready input
        // source under unrelated-fd saturation.
        let mut pre_read_hardware_input = service_hardware_input;
        let pre_read_input_promoted = matches!(
            promote_native_input_before_wayland_read(
                dispatch_wayland,
                &mut pre_read_hardware_input,
                || { input_devices.ready_nonblocking() },
            )?,
            NativePreReadInputDecision::PromoteInputEpoch
        );
        if pre_read_hardware_input {
            service_hardware_input = true;
            service_input = true;
        }
        let pre_read_probe_end = if pre_read_probe_performed && timing_enabled {
            Some(capture_timing_point()?)
        } else {
            None
        };
        let mut pre_read_observation = NativePointerPreReadObservation {
            probe_performed: pre_read_probe_performed,
            input_promoted: pre_read_input_promoted,
            pre_read_probe_start,
            pre_read_probe_end,
            batch: None,
            ..Default::default()
        };
        // A serviceable native input queue owns the semantic epoch.  Read-side
        // Wayland work is intentionally performed after that epoch so requests
        // that create or alter input resources cannot reinterpret its events.
        let pending_constraint_requests_before_read =
            server.pointer_constraint_backend_request_count();
        if dispatch_wayland && !service_hardware_input {
            let wayland_read_start = timing_enabled.then(capture_timing_point).transpose()?;
            let tick_start = Instant::now();
            let (dispatch_accepted, dispatch_pacing_readiness_changed) =
                server.dispatch_wayland_with_outcome()?;
            input_state.cancel_keyboard_repeat_if_shortcut_inhibited(
                server.keyboard_shortcut_inhibition_snapshot(),
            );
            if wayland_read_start.is_some() {
                let wayland_read_end = capture_timing_point()?;
                pre_read_observation.wayland_read_start = wayland_read_start;
                pre_read_observation.wayland_read_end = Some(wayland_read_end);
            }
            render_telemetry.resource_efficiency.record_client_flush();
            accepted = dispatch_accepted;
            tick_us = elapsed_micros(tick_start);
            pacing_readiness_changed = dispatch_pacing_readiness_changed;
        }
        let mut pending_constraint_requests_after_read =
            server.pointer_constraint_backend_request_count();
        if dispatch_wayland && !service_hardware_input {
            native_pointer_debug_log_lazy(|| {
                format!(
                    "wayland.input_read dispatch after_epoch=false pending={} queued_during_read={}",
                    pending_constraint_requests_after_read,
                    pending_constraint_requests_after_read
                        .saturating_sub(pending_constraint_requests_before_read),
                )
            });
        }
        let mut skipped_input_repaints = 0usize;
        let mut completed_input_epoch = None;
        if service_input {
            #[cfg(test)]
            if service_hardware_input {
                native_io_recorder.record(NativeIoOperation::RawInputAction);
            }
            if timing_enabled {
                pointer_timing.record_input_service_start(monotonic_now_ns()?);
            }
            server.begin_native_input_batch();
            if service_hardware_input {
                let continuation = input_epoch.backlog_pending();
                let input_epoch_id = input_epoch.begin(continuation);
                let constraint = pointer_constraint_backend
                    .active
                    .as_ref()
                    .map(|constraint| (constraint.id, constraint.mode));
                input_state.set_native_input_epoch_debug(
                    Some(input_epoch_id),
                    constraint.map(|(id, _)| id),
                );
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch begin id={} continuation={} constraint={:?} backlog_pending={} wayland_read_deferred={}",
                        input_epoch_id,
                        continuation,
                        constraint,
                        input_epoch.backlog_pending(),
                        true,
                    )
                });
                let input_drain_start = Instant::now();
                let libinput_dispatch_start_at_ns = (timing_enabled
                    && !continuation
                    && matches!(
                        input_devices.kind(),
                        NativeInputBackendKind::LibseatLibinputUdev
                            | NativeInputBackendKind::DirectLibinputUdev
                    ))
                .then(monotonic_now_ns)
                .transpose()?;
                let dispatch_succeeded = continuation || input_devices.begin_semantic_epoch();
                if let Some(start_ns) = libinput_dispatch_start_at_ns {
                    pointer_timing.record_libinput_dispatch(start_ns, monotonic_now_ns()?);
                }
                let queue_drain_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
                let queue_drain_start = Instant::now();
                if dispatch_succeeded {
                    input_devices.drain_epoch_chunk_into(input_batch);
                } else {
                    input_batch.raw.clear();
                    input_batch.coalesced.clear();
                    input_batch.budget_exhausted = false;
                }
                let queue_drain_end_at_ns = if timing_enabled {
                    Some(monotonic_now_ns()?)
                } else if cursor_trace_enabled {
                    monotonic_now_ns().ok()
                } else {
                    None
                };
                if let Some(start_ns) = queue_drain_start_at_ns {
                    pointer_timing.record_queue_drain(
                        start_ns,
                        queue_drain_end_at_ns.expect("timing end recorded with timing start"),
                    );
                    pointer_timing.record_native_batch_materialized(
                        queue_drain_end_at_ns.expect("timing end recorded with timing start"),
                    );
                }
                input_drain_us = elapsed_micros(input_drain_start);
                raw_input_events = input_batch.raw.len();
                // The backend state captured here is authoritative for every event in
                // this epoch. Protocol progress below may queue a new transition, but
                // it cannot change the native semantics of this materialized batch.
                for _ in 0..raw_input_events {
                    render_telemetry
                        .resource_efficiency
                        .record_raw_input_event();
                }
                input_event_timestamp_usec = matches!(
                    input_devices.kind(),
                    NativeInputBackendKind::LibseatLibinputUdev
                        | NativeInputBackendKind::DirectLibinputUdev
                )
                .then(|| {
                    input_batch
                        .raw
                        .iter()
                        .filter_map(|event| event.timestamp_usec())
                        .max()
                })
                .flatten();
                let oldest_input_timestamp_usec = input_batch
                    .raw
                    .iter()
                    .filter_map(|event| event.timestamp_usec())
                    .min();
                let newest_input_timestamp_usec = input_batch
                    .raw
                    .iter()
                    .filter_map(|event| event.timestamp_usec())
                    .max();
                let raw_pointer_motion = if cursor_trace_enabled {
                    super::cursor_responsiveness::pointer_motion_event_stats(&input_batch.raw)
                } else {
                    Default::default()
                };
                input_batch.coalesce_pointer_motion_events();
                coalesced_input_events = input_batch.coalesced.len();
                let coalesced_pointer_motion_events = if cursor_trace_enabled {
                    super::cursor_responsiveness::pointer_motion_event_stats(&input_batch.coalesced)
                        .count
                } else {
                    0
                };
                if input_batch
                    .coalesced
                    .iter()
                    .copied()
                    .any(NativeHardwareInputEvent::is_meaningful_user_activity)
                {
                    server.notify_user_activity();
                }
                let timing_batch = NativePointerTimingBatch {
                    raw_events: raw_input_events as u32,
                    coalesced_events: coalesced_input_events as u32,
                    oldest_hardware_timestamp_us: oldest_input_timestamp_usec,
                    newest_hardware_timestamp_us: newest_input_timestamp_usec,
                };
                if timing_enabled {
                    pointer_timing.observe_first_batch(timing_batch, monotonic_now_ns()?);
                    if pre_read_input_promoted {
                        pre_read_observation.batch = Some(timing_batch);
                    }
                }
                let cursor_motion_sample_id =
                    if cursor_trace_enabled && raw_pointer_motion.count > 0 {
                        cursor_responsiveness.record_motion_batch(
                            raw_pointer_motion.count,
                            coalesced_pointer_motion_events,
                            || {
                                Some(super::cursor_responsiveness::CursorMotionBatchTiming {
                                    input_batch_materialized_at_ns: queue_drain_end_at_ns?,
                                    dispatch_started_at_ns: monotonic_now_ns().ok()?,
                                    source_oldest_timestamp_usec: raw_pointer_motion
                                        .oldest_timestamp_usec,
                                    source_newest_timestamp_usec: raw_pointer_motion
                                        .newest_timestamp_usec,
                                    hit_test_before: server.pointer_input_metrics_snapshot().into(),
                                })
                            },
                        )
                    } else {
                        None
                    };
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch batch id={:?} raw={} coalesced={} oldest_ts_us={:?} newest_ts_us={:?} budget_exhausted={} continuation={}",
                        input_epoch_id,
                        raw_input_events,
                        coalesced_input_events,
                        oldest_input_timestamp_usec,
                        newest_input_timestamp_usec,
                        input_batch.budget_exhausted,
                        input_batch.budget_exhausted,
                    )
                });
                for _ in 0..coalesced_input_events {
                    render_telemetry
                        .resource_efficiency
                        .record_coalesced_input_event();
                }
                for (event_index, event) in input_batch.coalesced.drain(..).enumerate() {
                    let may_change_pointer_constraints = event.may_change_pointer_constraints();
                    let symbolic = match event {
                        NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
                            code,
                            pressed: true,
                            ..
                        }) => Some(native_keyboard_symbolic_snapshot(
                            server.keyboard_binding_translation(u32::from(code)),
                        )),
                        _ => None,
                    };
                    let mut effect = input_state.reconcile_keyboard_shortcut_inhibition(
                        server.keyboard_shortcut_inhibition_snapshot(),
                    );
                    input_state.trace_semantic_input_event(input_epoch_id, event_index, &event);
                    let now_ns = monotonic_now_ns()?;
                    effect.append(
                        input_state
                            .handle_hardware_input_event_at_with_symbolic(event, symbolic, now_ns),
                    );
                    if let Some((x, y)) = effect.pointer_motion {
                        // Shaking while dragging or inside a confined game is
                        // not a request to find the cursor.
                        if input_state.pointer_buttons_held()
                            || input_state.pointer_constraint != NativePointerConstraintState::None
                        {
                            cursor_manager.interrupt_cursor_shake();
                        } else if cursor_manager.note_pointer_motion(x, y, Instant::now()) {
                            *queued_redraw_requested = true;
                        }
                    }
                    let observe_hot_corner =
                        effect.pointer_motion.is_some() && input_state.hot_corners.enabled();
                    if effect.pointer_motion.is_some() || effect.relative_motion.is_some() {
                        render_telemetry.resource_efficiency.record_pointer_sample();
                    }
                    let effect_requested_redraw = effect.redraw_requested;
                    let cursor_visible =
                        resolve_native_cursor_for_server(server, input_state).visible;
                    if let Err(error) = apply_cursor_position(
                        atomic_cursor,
                        legacy_cursor,
                        effect.cursor_position,
                        cursor_visible,
                        *cursor_preference,
                        cursor_render_mode,
                        perf,
                    ) {
                        if *cursor_preference == NativeCursorPreference::Hardware {
                            let shutdown_result = acquire_watches.shutdown(event_loop);
                            let _ = server.end_native_input_batch();
                            shutdown_result?;
                            return Err(error.into());
                        }
                        let _ = server.end_native_input_batch();
                        return Err(error.into());
                    }
                    let application = match apply_native_input_effect(
                        effect,
                        NativeInputApplyContext {
                            server,
                            binding_action_catalog: input_state.binding_manager.action_catalog(),
                            perf,
                            resize_perf,
                            cursor_mode: *cursor_render_mode,
                            app_gpu_policy: *effective_app_gpu_policy,
                            process_supervisor,
                            xwayland: xwayland_app_environment,
                        },
                    ) {
                        Ok(application) => application,
                        Err(error) => {
                            let _ = server.end_native_input_batch();
                            return Err(error);
                        }
                    };
                    if observe_hot_corner {
                        input_state
                            .observe_hot_corner_motion(now_ns, server.hot_corner_actions_allowed());
                    }
                    super::system_action_io::submit_input_application_system_actions(
                        system_action_transport,
                        event_loop,
                        input_state,
                        &application,
                        perf,
                    );
                    vt_switch_requested = vt_switch_requested.or(application.vt_switch_requested);
                    if application.exit_requested {
                        cycle.shutdown_requested = true;
                        break;
                    }
                    if let Some(launch) = application.launch {
                        log_native_app_spawn(perf, &launch);
                        pending_launches.push_back(launch);
                    }
                    if effect_requested_redraw && !application.redraw_requested {
                        skipped_input_repaints = skipped_input_repaints.saturating_add(1);
                    }
                    redraw_requested |= application.redraw_requested;
                    let interaction_reconciled = reconcile_trigger_liveness(
                        server,
                        input_state,
                        TriggerLivenessPoint::Event(event_index),
                    );
                    redraw_requested |= interaction_reconciled;
                    // A semantic input epoch cannot perform a client read-side
                    // dispatch. Remember the narrow native-only progression request
                    // and service it once after the epoch has ended.
                    if input_requires_full_server_progression(
                        dispatch_wayland,
                        may_change_pointer_constraints,
                    ) {
                        input_epoch.request_deferred_wayland_progression();
                        native_pointer_debug_log_lazy(|| {
                            format!(
                                "wayland.input_read deferred epoch={:?} reason=protocol_progression",
                                input_epoch.active_id(),
                            )
                        });
                    }
                }
                let interaction_reconciled =
                    reconcile_trigger_liveness(server, input_state, TriggerLivenessPoint::BatchEnd);
                redraw_requested |= interaction_reconciled;
                completed_input_epoch = Some(input_epoch_id);
                input_epoch.finish(input_batch.budget_exhausted);
                native_pointer_debug_log_lazy(|| {
                    format!(
                        "input.semantic_epoch end id={:?} raw={} coalesced={} budget_exhausted={} backlog_pending={}",
                        completed_input_epoch,
                        raw_input_events,
                        coalesced_input_events,
                        input_batch.budget_exhausted,
                        input_epoch.backlog_pending(),
                    )
                });
                if !input_epoch.backlog_pending() {
                    input_state.set_native_input_epoch_debug(None, None);
                }
                if cursor_trace_enabled && raw_pointer_motion.count > 0 {
                    let cursor_epoch = atomic_cursor.as_ref().map(|cursor| cursor.desired_epoch());
                    if let Some(sample_id) = cursor_motion_sample_id {
                        if let Some(dispatch_completed_at_ns) = monotonic_now_ns().ok() {
                            cursor_responsiveness.complete_motion_batch(
                                sample_id,
                                *output_id,
                                cursor_epoch,
                                dispatch_completed_at_ns,
                                server.pointer_input_metrics_snapshot().into(),
                            );
                        }
                        cycle.cursor_motion_sample_id = Some(sample_id);
                    } else if let Some(cursor_epoch) = cursor_epoch {
                        cursor_responsiveness.note_cursor_epoch(*output_id, cursor_epoch);
                    }
                }
            }
            // Apply timed input after the hardware queue so motion away and
            // button presses can cancel a dwell before it fires.
            for (is_hot_corner, service_due) in
                [(false, service_keyboard_repeat), (true, service_hot_corner)]
            {
                if (is_hot_corner && cycle.shutdown_requested)
                    || !should_service_input_deadline(service_due, input_epoch.backlog_pending())
                {
                    continue;
                }
                let inhibition = server.keyboard_shortcut_inhibition_snapshot();
                let mut effect = input_state.reconcile_keyboard_shortcut_inhibition(inhibition);
                let now_ns = monotonic_now_ns()?;
                if is_hot_corner {
                    if let Some(action) = input_state.take_hot_corner_action(now_ns)
                        && server.hot_corner_actions_allowed()
                        && server.last_pointer_position()
                            == (input_state.cursor_x, input_state.cursor_y)
                    {
                        effect.append(hot_corner_effect(action, server));
                    }
                } else {
                    let symbolic_repeat = if input_state.keyboard_repeat_generation()
                        == keyboard_repeat_generation
                        && input_state.keyboard_repeat_due(now_ns)
                    {
                        input_state.keyboard_repeat_symbolic_keycode().map(|code| {
                            native_keyboard_symbolic_snapshot(
                                server.keyboard_binding_translation(u32::from(code)),
                            )
                        })
                    } else {
                        None
                    };
                    effect.append(
                        input_state.service_keyboard_repeat_if_unchanged_with_symbolic(
                            now_ns,
                            keyboard_repeat_generation,
                            symbolic_repeat,
                        ),
                    );
                }
                let effect_requested_redraw = effect.redraw_requested;
                if let Err(error) = apply_cursor_position(
                    atomic_cursor,
                    legacy_cursor,
                    effect.cursor_position,
                    resolve_native_cursor_for_server(server, input_state).visible,
                    *cursor_preference,
                    cursor_render_mode,
                    perf,
                ) {
                    if *cursor_preference == NativeCursorPreference::Hardware {
                        let shutdown_result = acquire_watches.shutdown(event_loop);
                        let _ = server.end_native_input_batch();
                        shutdown_result?;
                        return Err(error.into());
                    }
                    let _ = server.end_native_input_batch();
                    return Err(error.into());
                }
                let application = match apply_native_input_effect(
                    effect,
                    NativeInputApplyContext {
                        server,
                        binding_action_catalog: input_state.binding_manager.action_catalog(),
                        perf,
                        resize_perf,
                        cursor_mode: *cursor_render_mode,
                        app_gpu_policy: *effective_app_gpu_policy,
                        process_supervisor,
                        xwayland: xwayland_app_environment,
                    },
                ) {
                    Ok(application) => application,
                    Err(error) => {
                        let _ = server.end_native_input_batch();
                        return Err(error);
                    }
                };
                super::system_action_io::submit_input_application_system_actions(
                    system_action_transport,
                    event_loop,
                    input_state,
                    &application,
                    perf,
                );
                vt_switch_requested = vt_switch_requested.or(application.vt_switch_requested);
                if application.exit_requested {
                    cycle.shutdown_requested = true;
                }
                if let Some(launch) = application.launch {
                    log_native_app_spawn(perf, &launch);
                    pending_launches.push_back(launch);
                }
                if effect_requested_redraw && !application.redraw_requested {
                    skipped_input_repaints = skipped_input_repaints.saturating_add(1);
                }
                redraw_requested |= application.redraw_requested;
                redraw_requested |=
                    reconcile_trigger_liveness(server, input_state, TriggerLivenessPoint::BatchEnd);
            }
            let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
            if let Err(error) = synchronize_cursor_state_for_server(
                server,
                atomic_cursor,
                legacy_cursor,
                input_state,
            ) {
                let _ = server.end_native_input_batch();
                return Err(error.into());
            }
            if let Some(start_ns) = cursor_sync_start_at_ns {
                pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
            }
            let effective_cursor_visible =
                resolve_native_cursor_for_server(server, input_state).visible;
            let now_ns = monotonic_now_ns()?;
            let cursor_service_opportunity = if *cursor_scheduling_policy
                == NativeCursorSchedulingPolicy::Auto
            {
                let now = MonotonicTimestampNs::new(now_ns);
                let cursor_dispatch_budget_ns = kms_commit_worker.as_ref().map_or(
                    crate::native_output::kms_worker::DISPATCH_GUARD_NS,
                    |worker| {
                        worker.dispatch_budget_ns(
                            crate::native_output::kms_worker::KmsServiceClass::CursorPlaneDelta,
                            output_epoch.get(),
                        )
                    },
                );
                let pending_target = pending_fixed_target_for_scanout(scanout)?;
                plan_runtime_cursor_service_opportunity(
                    presentation_deadline,
                    cursor_timing,
                    now,
                    cursor_primary_ordering_target(*scheduled_presentation_target, pending_target),
                    cursor_dispatch_budget_ns,
                    cursor_output_arbitration.service_opportunity(),
                    self.head.kms_commit_worker_transport,
                    self.head
                        .confirmed_kms_presentation
                        .vrr_request_confirmed_for(output_epoch.get()),
                )
            } else {
                None
            };
            let _ = observe_atomic_cursor_output_liveness_with_policy(
                atomic_cursor.as_ref(),
                cursor_output_arbitration,
                frame_scheduler,
                now_ns,
                *cursor_render_mode,
                effective_cursor_visible,
                *cursor_scheduling_policy,
                cursor_service_opportunity,
            );
            let client_flush = server.end_native_input_batch()?;
            if timing_enabled {
                pointer_timing.record_input_service_end(monotonic_now_ns()?);
            }
            if client_flush {
                render_telemetry.resource_efficiency.record_client_flush();
            }
        }
        let deferred_wayland_progression = if !input_epoch.backlog_pending() {
            input_epoch.take_deferred_wayland_progression()
        } else {
            false
        };
        let input_backlog_continuation = service_hardware_input && input_epoch.backlog_pending();
        let should_dispatch_after_input = service_hardware_input
            && !input_backlog_continuation
            && (dispatch_wayland || deferred_wayland_progression);
        if should_dispatch_after_input {
            let wayland_read_start = timing_enabled.then(capture_timing_point).transpose()?;
            let tick_start = Instant::now();
            let pending_before_read = server.pointer_constraint_backend_request_count();
            let (dispatch_accepted, dispatch_pacing_readiness_changed) =
                server.dispatch_wayland_with_outcome()?;
            input_state.cancel_keyboard_repeat_if_shortcut_inhibited(
                server.keyboard_shortcut_inhibition_snapshot(),
            );
            if wayland_read_start.is_some() {
                let wayland_read_end = capture_timing_point()?;
                pre_read_observation.wayland_read_start = wayland_read_start;
                pre_read_observation.wayland_read_end = Some(wayland_read_end);
            }
            accepted = dispatch_accepted;
            tick_us = elapsed_micros(tick_start);
            pacing_readiness_changed = dispatch_pacing_readiness_changed;
            render_telemetry.resource_efficiency.record_client_flush();
            pending_constraint_requests_after_read =
                server.pointer_constraint_backend_request_count();
            native_pointer_debug_log_lazy(|| {
                format!(
                    "wayland.input_read dispatch after_epoch=true pending={} queued_during_read={}",
                    pending_constraint_requests_after_read,
                    pending_constraint_requests_after_read.saturating_sub(pending_before_read),
                )
            });
            if deferred_wayland_progression {
                redraw_requested |= server.progress_surface_pacing(monotonic_now_ns()?)?;
            }
        }
        let current_toplevels = server.xdg_toplevels();
        if current_toplevels > *known_toplevels {
            for _ in *known_toplevels..current_toplevels {
                let app_id = server.last_app_id().unwrap_or("unknown").to_string();
                if let Some(launch) = pending_launches.pop_front() {
                    perf.log("app.first_toplevel", || {
                        vec![
                            NativePerfField::str("program", launch.program.clone()),
                            NativePerfField::str("command", launch.command.clone()),
                            NativePerfField::str("source", launch.source.as_str()),
                            NativePerfField::u64("pid", u64::from(launch.pid)),
                            NativePerfField::str("app_id", app_id.clone()),
                            NativePerfField::u64("spawn_us", launch.spawn_us),
                            NativePerfField::u64("elapsed_us", elapsed_micros(launch.started_at)),
                            NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                        ]
                    });
                } else {
                    perf.log("app.toplevel", || {
                        vec![
                            NativePerfField::str("app_id", app_id.clone()),
                            NativePerfField::usize("surfaces", server.renderable_surfaces().len()),
                            NativePerfField::usize("total_toplevels", current_toplevels),
                        ]
                    });
                }
            }
            *known_toplevels = current_toplevels;
        }
        if accepted > 0 {
            println!(
                "accepted {accepted} client(s); total {}",
                server.accepted_clients()
            );
        }
        let final_settlement_timing_enabled = timing_enabled
            && input_epoch.constraint_settlement_allowed()
            && server.pointer_constraint_backend_request_count() > 0;
        let final_settlement_start = final_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        let final_settlement = settle_native_pointer_constraint_backend_requests(
            input_epoch,
            server,
            pointer_constraint_backend,
            input_state,
            *cursor_render_mode,
            if let Some(epoch) = completed_input_epoch {
                NativeInputConstraintSettlementPoint::AfterInputEpoch(Some(epoch))
            } else {
                NativeInputConstraintSettlementPoint::BeforeInputEpoch
            },
            final_settlement_timing_enabled,
        )?;
        let final_settlement_end = final_settlement_timing_enabled
            .then(capture_timing_point)
            .transpose()?;
        pre_read_observation.constraint_settlement_start = final_settlement_start;
        pre_read_observation.constraint_settlement_end = final_settlement_end;
        let final_transition_evidence = final_settlement.selected_transition;
        if let Some(evidence) = final_transition_evidence {
            pre_read_observation.constraint_activation_start =
                evidence.action_timing.activation_start;
            pre_read_observation.constraint_activation_end = evidence.action_timing.activation_end;
            pre_read_observation.wayland_flush_start = evidence.action_timing.wayland_flush_start;
            pre_read_observation.wayland_flush_end = evidence.action_timing.wayland_flush_end;
            pre_read_observation.constraint_region_resolution_duration_ns =
                evidence.constraint_region_resolution_duration_ns;
            pre_read_observation.constraint_region_resolution_thread_cpu_ns =
                evidence.constraint_region_resolution_thread_cpu_ns;
            pre_read_observation.transition_context = evidence.transition_context;
        } else {
            pre_read_observation.constraint_activation_start = None;
            pre_read_observation.constraint_activation_end = None;
            pre_read_observation.wayland_flush_start = None;
            pre_read_observation.wayland_flush_end = None;
            pre_read_observation.constraint_region_resolution_duration_ns = None;
            pre_read_observation.constraint_region_resolution_thread_cpu_ns = None;
            pre_read_observation.transition_context = None;
        }
        redraw_requested |= final_settlement.redraw_requested;
        if routing_transition.is_none() {
            routing_transition = final_transition_evidence.map(|evidence| evidence.transition);
        }
        if timing_enabled && let Some(evidence) = final_transition_evidence {
            let committed_at = capture_timing_point()?;
            pointer_timing.record_routing_transition_committed_with_pre_read_timed(
                timing_transition(evidence.transition),
                committed_at,
                pre_read_observation,
            );
        }
        let cursor_sync_start_at_ns = timing_enabled.then(monotonic_now_ns).transpose()?;
        if let Err(error) =
            synchronize_cursor_state_for_server(server, atomic_cursor, legacy_cursor, input_state)
        {
            return Err(error.into());
        }
        if let Some(start_ns) = cursor_sync_start_at_ns {
            pointer_timing.record_cursor_sync(start_ns, monotonic_now_ns()?);
        }
        if timing_enabled {
            pointer_timing.record_dispatch_return(monotonic_now_ns()?);
        }
        if let Some(event_timestamp_us) = input_event_timestamp_usec {
            let dispatch_latency_us = monotonic_now_ns()?
                .saturating_div(1_000)
                .saturating_sub(event_timestamp_us);
            perf.log("native.input_dispatch", || {
                vec![
                    NativePerfField::usize("events", coalesced_input_events),
                    NativePerfField::u64("event_timestamp_us", event_timestamp_us),
                    NativePerfField::u64("dispatch_latency_us", dispatch_latency_us),
                ]
            });
        }
        cycle.present_us = present_us;
        cycle.pageflip_pending_at_tick = pageflip_pending_at_tick;
        cycle.tick_us = tick_us;
        cycle.accepted = accepted;
        cycle.redraw_requested = redraw_requested;
        cycle.skipped_input_repaints = skipped_input_repaints;
        cycle.input_drain_us = input_drain_us;
        cycle.raw_input_events = raw_input_events;
        cycle.coalesced_input_events = coalesced_input_events;
        Ok(NativeWaylandInputDispatchOutcome {
            pacing_readiness_changed,
            routing_transition,
            vt_switch_requested,
        })
    }
}

#[cfg(test)]
mod tests {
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
            window_slide_back: args.window_slide_back,
            fullscreen_workspace: args.fullscreen_workspace,
            preset: args.preset,
            speed: args.speed,
            overrides: args.overrides,
            slot_speeds: args.slot_speeds,
        };
        let configuration =
            oblivion_one::animation_control::AnimationConfiguration::from_document(document)
                .unwrap();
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
            MaterialSetError::UnsupportedCapability(
                oblivion_one::material::MaterialDimension::Blur,
            ),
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
            import_attempts: 2,
            import_failures: 1,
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
        let source = include_str!("cycle_dispatch.rs");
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
            serde_json::from_value::<KeyboardLayoutSetArgs>(serde_json::json!({"index": 1}))
                .is_ok()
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
            let snapshot: oblivion_one::control_snapshots::KeyboardLayoutSnapshot =
                snapshot(response);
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
            ConstraintTransition::ActivateConfined(generation) => {
                ConstraintMode::Confined(generation)
            }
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
}

fn cursor_failure(
    id: u64,
    error: oblivion_one::cursor_manager::CursorManagerError,
) -> ControlResponse {
    let code = if matches!(
        error,
        oblivion_one::cursor_manager::CursorManagerError::ResourceBusy
            | oblivion_one::cursor_manager::CursorManagerError::PersistenceBusy
            | oblivion_one::cursor_manager::CursorManagerError::WorkerUnavailable
    ) {
        ControlErrorCode::Internal
    } else {
        ControlErrorCode::InvalidArgument
    };
    ControlResponse::failure(
        id,
        ControlError::new(code, "cursor command failed").with_detail(error.detail()),
    )
}

fn map_cursor_io_error(error: CursorIoError) -> oblivion_one::cursor_manager::CursorManagerError {
    match error {
        CursorIoError::Load(error) => match error {
            oblivion_one::cursor_theme::CursorThemeLoadError::ThemeNotFound => {
                oblivion_one::cursor_manager::CursorManagerError::ThemeNotFound
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::RequiredPointerMissing => {
                oblivion_one::cursor_manager::CursorManagerError::RequiredPointerMissing
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileReadFailed => {
                oblivion_one::cursor_manager::CursorManagerError::CursorFileReadFailed
            }
            oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileInvalid
            | oblivion_one::cursor_theme::CursorThemeLoadError::CursorFileTooLarge
            | oblivion_one::cursor_theme::CursorThemeLoadError::FrameBoundsExceeded => {
                oblivion_one::cursor_manager::CursorManagerError::CursorFileInvalid
            }
        },
        CursorIoError::Persistence(error) => match error {
            oblivion_one::cursor_persistence::CursorPersistenceError::Missing => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigMissing
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Invalid => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigInvalid
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Insecure => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigInsecure
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::WriteFailed => {
                oblivion_one::cursor_manager::CursorManagerError::ConfigWriteFailed
            }
            oblivion_one::cursor_persistence::CursorPersistenceError::Busy => {
                oblivion_one::cursor_manager::CursorManagerError::PersistenceBusy
            }
        },
        CursorIoError::WorkerPanicked | CursorIoError::WorkerUnavailable => {
            oblivion_one::cursor_manager::CursorManagerError::WorkerUnavailable
        }
    }
}

fn cursor_argument_failure(id: u64) -> ControlResponse {
    ControlResponse::failure(
        id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "invalid cursor arguments",
        )
        .with_detail("invalid_cursor_arguments"),
    )
}

fn keyboard_layout_argument_failure(id: u64) -> ControlResponse {
    ControlResponse::failure(
        id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "invalid keyboard layout arguments",
        )
        .with_detail("invalid_keyboard_layout_arguments"),
    )
}

fn material_snapshot_response(
    id: u64,
    snapshot: oblivion_one::material::MaterialSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(ControlErrorCode::Internal, "material snapshot failed"),
        ),
    }
}

fn material_program_catalog_response(
    id: u64,
    snapshot: oblivion_one::material_program::MaterialProgramCatalogSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program catalog snapshot failed",
            ),
        ),
    }
}

fn material_program_selection_response(
    id: u64,
    snapshot: oblivion_one::material_program::MaterialProgramSelectionSnapshot,
) -> ControlResponse {
    match serde_json::to_value(snapshot) {
        Ok(result) => ControlResponse::success(id, result),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program selection snapshot failed",
            ),
        ),
    }
}

fn material_program_parameter_set_failure_response(
    id: u64,
    error: oblivion_one::material_program::MaterialProgramParameterMutationError,
) -> ControlResponse {
    use oblivion_one::material_program::MaterialProgramParameterMutationError as Error;

    match error {
        Error::InvalidConfiguration
        | Error::UnknownProgram
        | Error::Unqualified
        | Error::UnknownParameter
        | Error::InvalidParameterValue => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material program parameter configuration is invalid",
            ),
        ),
        Error::StaleSchema => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material program parameter schema is stale",
            )
            .with_detail("stale_material_program_schema"),
        ),
        Error::GenerationExhausted | Error::Persistence(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material program parameter configuration was not saved",
            ),
        ),
    }
}

fn material_program_set_failure_response(
    id: u64,
    error: oblivion_one::compositor::MaterialProgramSetError,
) -> ControlResponse {
    match error {
        oblivion_one::compositor::MaterialProgramSetError::InvalidConfiguration
        | oblivion_one::compositor::MaterialProgramSetError::UnknownProgram
        | oblivion_one::compositor::MaterialProgramSetError::Unqualified => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::InvalidArgument,
                    "requested material program is invalid or unqualified",
                ),
            )
        }
        error @ oblivion_one::compositor::MaterialProgramSetError::Persistence(_) => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "material program configuration was not saved",
                )
                .with_detail(error.to_string()),
            )
        }
    }
}

fn material_set_failure_response(id: u64, error: MaterialSetError) -> ControlResponse {
    match error {
        MaterialSetError::Invalid => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "invalid material configuration",
            ),
        ),
        MaterialSetError::UnsupportedCapability(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::InvalidArgument,
                "material override is unsupported by the active renderer",
            ),
        ),
        error @ MaterialSetError::Persistence(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "material configuration was not saved",
            )
            .with_detail(error.to_string()),
        ),
    }
}

fn keyboard_layout_failure(
    id: u64,
    error: oblivion_one::compositor::KeyboardLayoutControlError,
) -> ControlResponse {
    match error {
        oblivion_one::compositor::KeyboardLayoutControlError::InvalidIndex { index, count } => {
            ControlResponse::failure(
                id,
                ControlError::new(
                    ControlErrorCode::InvalidArgument,
                    format!("keyboard layout index {index} is out of range for {count} layouts"),
                )
                .with_detail("invalid_keyboard_layout_index"),
            )
        }
        oblivion_one::compositor::KeyboardLayoutControlError::Unavailable(_) => {
            ControlResponse::failure(
                id,
                ControlError::new(ControlErrorCode::Internal, "keyboard state unavailable")
                    .with_detail("keyboard_state_unavailable"),
            )
        }
        oblivion_one::compositor::KeyboardLayoutControlError::Internal(message) => {
            ControlResponse::failure(id, ControlError::new(ControlErrorCode::Internal, message))
        }
    }
}

fn cursor_snapshot_response(runtime: &NativeRuntime, id: u64) -> ControlResponse {
    match serde_json::to_value(runtime.cursor_snapshot()) {
        Ok(snapshot) => ControlResponse::success(id, snapshot),
        Err(_) => ControlResponse::failure(
            id,
            ControlError::new(
                ControlErrorCode::Internal,
                "cursor snapshot serialization failed",
            )
            .with_detail("cursor_snapshot_internal"),
        ),
    }
}

fn cursor_configuration_doctor_severity(
    runtime_available: bool,
    active_theme_available: bool,
    software_fallback_available: bool,
    active_matches_desired: bool,
    persistence: oblivion_one::control_snapshots::CursorPersistenceSnapshot,
    asset_source: oblivion_one::control_snapshots::CursorAssetSource,
) -> DoctorSeverity {
    use oblivion_one::control_snapshots::{CursorAssetSource, CursorPersistenceSnapshot};

    if !runtime_available || (!active_theme_available && !software_fallback_available) {
        return DoctorSeverity::Error;
    }
    if !active_matches_desired {
        return DoctorSeverity::Warning;
    }
    if matches!(asset_source, CursorAssetSource::BuiltinFallback) {
        return DoctorSeverity::Warning;
    }
    match persistence {
        CursorPersistenceSnapshot::Invalid
        | CursorPersistenceSnapshot::Insecure
        | CursorPersistenceSnapshot::WriteFailed => DoctorSeverity::Warning,
        CursorPersistenceSnapshot::Saved | CursorPersistenceSnapshot::Missing => DoctorSeverity::Ok,
    }
}

fn doctor_check(id: &str, severity: DoctorSeverity, summary: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        id: id.to_string(),
        severity,
        summary: summary.into(),
        detail: None,
    }
}

fn doctor_check_with_detail(
    id: &str,
    severity: DoctorSeverity,
    summary: impl Into<String>,
    detail: impl Into<String>,
) -> DoctorCheck {
    DoctorCheck {
        id: id.to_string(),
        severity,
        summary: summary.into(),
        detail: Some(detail.into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectScanoutDoctorFormat {
    fourcc: u32,
    name: &'static str,
    modifier: Option<u64>,
    proven_opaque: bool,
    primary_plane_supported: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DirectScanoutDoctorScene {
    scene_candidate: bool,
    scene_root: Option<u32>,
    scanout_source: Option<u32>,
    group_surfaces: Vec<String>,
    group_surfaces_truncated: bool,
    visible_above: Vec<String>,
    visible_above_truncated: bool,
    scanout_format: Option<DirectScanoutDoctorFormat>,
    opacity: &'static str,
    scene_blockers: Vec<&'static str>,
    effects_visible_instance_count: u32,
    effects_presentation_instance_count: u32,
    effects_culled_instance_count: u32,
    effects_outside_output_instance_count: u32,
    effects_occluded_instance_count: u32,
    effects_contributing_instance_count: u32,
    effect_requires_composition: bool,
    effects: Vec<String>,
    effects_truncated: bool,
    semantic_solitary_fullscreen: bool,
}

impl DirectScanoutDoctorScene {
    fn from_analysis(
        analysis: &DirectScanoutSceneAnalysis,
        semantic_solitary_fullscreen: bool,
        scanout_capabilities: Option<&DirectScanoutFeedbackCapabilities>,
        (visible_above, visible_above_truncated): (Vec<String>, bool),
        effects: &DirectScanoutEffectDoctorDetails,
    ) -> Self {
        const MAX_GROUP_SURFACES: usize = 32;
        let group = analysis.coverage.covering_application_group.as_ref();
        let scene_root = group.map(|group| group.root_surface_id);
        let scanout_source = group.and_then(|group| {
            group
                .covering_surface
                .as_ref()
                .map(|surface| surface.surface_id)
        });
        let source_order = group.and_then(|group| {
            let source_id = scanout_source?;
            group
                .surface_details
                .iter()
                .position(|surface| surface.surface_id == source_id)
        });
        let group_surfaces = group
            .map(|group| {
                group
                    .surface_details
                    .iter()
                    .take(MAX_GROUP_SURFACES)
                    .enumerate()
                    .map(|(order, surface)| {
                        let relation = match source_order {
                            Some(source_order) if order < source_order => "below_source",
                            Some(source_order) if order == source_order => "source",
                            Some(_) => "above_source",
                            None => "unselected",
                        };
                        format!(
                            "{{id:{} order:{} backend:{} buffer_source:{} format:{} target:{},{},{},{} relation:{}}}",
                            surface.surface_id,
                            order,
                            direct_scanout_doctor_backend(surface.backend),
                            direct_scanout_doctor_buffer_source(surface.buffer_source),
                            direct_scanout_doctor_format(surface.format),
                            surface.target.x(),
                            surface.target.y(),
                            surface.target.width(),
                            surface.target.height(),
                            relation,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let group_surfaces_truncated =
            group.is_some_and(|group| group.surface_details.len() > MAX_GROUP_SURFACES);
        let scanout_format = group
            .and_then(|group| group.covering_surface.as_ref())
            .and_then(|surface| {
                let format = surface.format?;
                let primary_plane_supported = surface.modifier.and_then(|modifier| {
                    scanout_capabilities
                        .map(|capabilities| capabilities.supports(format.as_fourcc(), modifier.0))
                });
                Some(DirectScanoutDoctorFormat {
                    fourcc: format.as_fourcc(),
                    name: direct_scanout_doctor_format_name(format),
                    modifier: surface.modifier.map(|modifier| modifier.0),
                    proven_opaque: analysis.coverage.opacity.is_proven_opaque(),
                    primary_plane_supported,
                })
            });
        Self {
            scene_candidate: analysis.candidate.is_some(),
            scene_root,
            scanout_source,
            group_surfaces,
            group_surfaces_truncated,
            visible_above,
            visible_above_truncated,
            scanout_format,
            opacity: analysis.coverage.opacity.as_str(),
            scene_blockers: analysis
                .blockers
                .reasons()
                .iter()
                .map(|reason| reason.as_str())
                .collect(),
            effects_visible_instance_count: effects.raw_instance_count,
            effects_presentation_instance_count: effects.presentation_instance_count,
            effects_culled_instance_count: effects.culled_instance_count,
            effects_outside_output_instance_count: effects.outside_output_instance_count,
            effects_occluded_instance_count: effects.occluded_instance_count,
            effects_contributing_instance_count: effects.contributing_instance_count,
            effect_requires_composition: effects.requires_composition,
            effects: effects.details.clone(),
            effects_truncated: effects.details_truncated,
            semantic_solitary_fullscreen,
        }
    }
}

fn direct_scanout_doctor_backend(backend: SurfaceRenderBackend) -> &'static str {
    match backend {
        SurfaceRenderBackend::NativeWayland => "wayland",
        SurfaceRenderBackend::Xwayland => "xwayland",
    }
}

fn direct_scanout_doctor_buffer_source(source: SurfaceBufferSource) -> &'static str {
    match source {
        SurfaceBufferSource::Shm => "shm",
        SurfaceBufferSource::Dmabuf => "dmabuf",
    }
}

fn direct_scanout_doctor_format(
    format: Option<oblivion_one::render_backend::buffer::DrmFormat>,
) -> String {
    format.map_or_else(
        || "unknown".to_string(),
        |format| format!("0x{:08x}", format.as_fourcc()),
    )
}

fn direct_scanout_doctor_format_name(format: DrmFormat) -> &'static str {
    match format {
        DrmFormat::Argb8888 => "ARGB8888",
        DrmFormat::Xrgb8888 => "XRGB8888",
        DrmFormat::Xbgr8888 => "XBGR8888",
        DrmFormat::Other(_) => "OTHER",
    }
}

fn direct_scanout_doctor_scanout_format(format: Option<&DirectScanoutDoctorFormat>) -> String {
    format.map_or_else(
        || "none".to_string(),
        |format| {
            format!(
                "{{fourcc:0x{:08x} name:{} modifier:{} proven_opaque:{} primary_plane_supported:{}}}",
                format.fourcc,
                format.name,
                format
                    .modifier
                    .map_or_else(|| "unknown".to_string(), |modifier| format!("0x{modifier:x}")),
                format.proven_opaque,
                format
                    .primary_plane_supported
                    .map_or_else(|| "unknown".to_string(), |supported| supported.to_string()),
            )
        },
    )
}

const MAX_DOCTOR_MODIFIERS: usize = 16;

fn format_dmabuf_feedback_source_format(fourcc: Option<u32>, modifiers: Option<&[u64]>) -> String {
    let Some(fourcc) = fourcc else {
        return "none".to_string();
    };
    let name = direct_scanout_doctor_format_name(DrmFormat::from_fourcc(fourcc));
    let Some(modifiers) = modifiers else {
        return format!("{{fourcc:0x{fourcc:08x} name:{name} modifiers:unavailable}}");
    };
    let displayed = modifiers
        .iter()
        .take(MAX_DOCTOR_MODIFIERS)
        .map(|modifier| format!("0x{modifier:016x}"))
        .collect::<Vec<_>>();
    format!(
        "{{fourcc:0x{fourcc:08x} name:{name} modifiers:[{}] modifiers_truncated:{}}}",
        displayed.join(","),
        modifiers.len() > MAX_DOCTOR_MODIFIERS,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectScanoutDoctorRuntime {
    direct_pending: bool,
    direct_inhibited: bool,
    worker_transport: &'static str,
    worker_running: bool,
    atomic_commit_pending: bool,
    ready_frame_queued: bool,
    output_render_in_progress: bool,
    pending_interactive_visual_work: bool,
    session_active: bool,
}

fn format_direct_scanout_doctor_detail(
    scene: &DirectScanoutDoctorScene,
    feature_state: FeatureState,
    runtime: DirectScanoutDoctorRuntime,
    counters: Option<&DirectScanoutCounters>,
) -> String {
    let scene_root = scene
        .scene_root
        .map_or_else(|| "none".to_string(), |root| root.to_string());
    let scanout_source = scene
        .scanout_source
        .map_or_else(|| "none".to_string(), |surface| surface.to_string());
    let scene_blockers = if scene.scene_blockers.is_empty() {
        "none".to_string()
    } else {
        scene.scene_blockers.join(",")
    };
    format!(
        "scene_candidate={} scene_root={} scanout_source={} scanout_format={} group_surfaces=[{}] group_surfaces_truncated={} visible_above=[{}] visible_above_truncated={} opacity={} effects_visible_instance_count={} effects_presentation_instance_count={} effects_culled_instance_count={} effects_outside_output_instance_count={} effects_occluded_instance_count={} effects_contributing_instance_count={} effect_requires_composition={} effects=[{}] effects_truncated={} scene_blockers={} semantic_solitary_fullscreen={} feature_state={} runtime={{direct_pending:{} direct_inhibited:{} worker_transport:{} worker_running:{} atomic_commit_pending:{} ready_frame_queued:{} output_render_in_progress:{} pending_interactive_visual_work:{} session_active:{}}} counters={}",
        scene.scene_candidate,
        scene_root,
        scanout_source,
        direct_scanout_doctor_scanout_format(scene.scanout_format.as_ref()),
        scene.group_surfaces.join(","),
        scene.group_surfaces_truncated,
        scene.visible_above.join(","),
        scene.visible_above_truncated,
        scene.opacity,
        scene.effects_visible_instance_count,
        scene.effects_presentation_instance_count,
        scene.effects_culled_instance_count,
        scene.effects_outside_output_instance_count,
        scene.effects_occluded_instance_count,
        scene.effects_contributing_instance_count,
        scene.effect_requires_composition,
        scene.effects.join(","),
        scene.effects_truncated,
        scene_blockers,
        scene.semantic_solitary_fullscreen,
        feature_state.as_str(),
        runtime.direct_pending,
        runtime.direct_inhibited,
        runtime.worker_transport,
        runtime.worker_running,
        runtime.atomic_commit_pending,
        runtime.ready_frame_queued,
        runtime.output_render_in_progress,
        runtime.pending_interactive_visual_work,
        runtime.session_active,
        format_direct_scanout_counters(counters),
    )
}

fn format_direct_scanout_counters(counters: Option<&DirectScanoutCounters>) -> String {
    let Some(counters) = counters else {
        return "unavailable".to_string();
    };
    format!(
        "{{candidate_checks:{} candidates_accepted:{} import_attempts:{} import_failures:{} test_only_attempts:{} test_only_rejections:{} real_submit_attempts:{} submit_rejections:{} submissions:{} presentations:{} entries:{} exits:{} first_blocker:{} last_blocker:{} blocker_set:{}}}",
        counters.candidate_checks,
        counters.candidates_accepted,
        counters.import_attempts,
        counters.import_failures,
        counters.test_only_attempts,
        counters.test_only_rejections,
        counters.real_submit_attempts,
        counters.submit_rejections,
        counters.submissions,
        counters.presentations,
        counters.entries,
        counters.exits,
        counters.first_blocker.unwrap_or("none"),
        counters.last_blocker.unwrap_or("none"),
        counters.blocker_set,
    )
}

impl NativeRuntime {
    pub(super) fn control_output_list_snapshot(&self) -> OutputListSnapshot {
        let now_ns = oblivion_one::native::event_loop::monotonic_now_ns().unwrap_or(0);
        let transaction = self
            .head
            .output_configuration_transactions
            .active()
            .map(|transaction| {
                let (state, error_code) = match &transaction.phase {
                    OutputConfigurationTransactionPhase::RollbackFailed { error_code } => (
                        OutputTransactionStateSnapshot::RollbackFailed,
                        Some(error_code.clone()),
                    ),
                    OutputConfigurationTransactionPhase::PendingConfirmation => {
                        (OutputTransactionStateSnapshot::PendingConfirmation, None)
                    }
                    OutputConfigurationTransactionPhase::PersistencePending => {
                        (OutputTransactionStateSnapshot::PersistencePending, None)
                    }
                    OutputConfigurationTransactionPhase::RollingBack => {
                        (OutputTransactionStateSnapshot::RollingBack, None)
                    }
                };
                let remaining_ms = self
                    .head
                    .output_configuration_transactions
                    .remaining_ms(now_ns)
                    .unwrap_or(0);
                OutputTransactionSnapshot {
                    id: transaction.id.get(),
                    output_id: transaction.output_id.clone(),
                    state,
                    applied_configuration_generation: transaction.applied_configuration_generation,
                    remaining_ms,
                    error_code,
                }
            });
        OutputListSnapshot {
            outputs: if self.head.scanout_destroyed {
                Vec::new()
            } else {
                vec![self.control_output_snapshot()]
            },
            total: if self.head.scanout_destroyed { 0 } else { 1 },
            truncated: false,
            transaction,
        }
    }

    fn dispatch_output_configure(
        &mut self,
        token: oblivion_one::native::event_loop::ReactorToken,
        request_id: u64,
        value: serde_json::Value,
    ) -> Option<ControlResponse> {
        let args = match serde_json::from_value::<OutputConfigureArgs>(value) {
            Ok(args) => args,
            Err(_) => {
                return Some(output_mutation_rejection(
                    request_id,
                    oblivion_one::control::ControlErrorCode::InvalidArgument,
                    "invalid output configuration request",
                ));
            }
        };
        let output_id = format!("output-{}", self.head.output_id.get());
        let mutation_busy = self.head.pending_output_configuration.is_some()
            || self
                .head
                .output_configuration_transactions
                .active()
                .is_some()
            || !self.head.output_configuration_transactions.can_begin()
            || self.pending_output_persistence.is_some()
            || self.output_persistence_compensation_required;
        let target = match validate_output_configuration_change(
            &args,
            &output_id,
            !self.head.scanout_destroyed,
            self.head.target,
            self.head.output_configuration_generation,
            &self.head.output_capabilities.modes,
            &self.head.output_capabilities.mode_inventory,
            mutation_busy,
            self.mode_selection_supported(),
            &self.head.scanout.supported_color_depths(),
        ) {
            Ok(target) => target,
            Err(error) => {
                return Some(output_mutation_rejection(
                    request_id,
                    error.code,
                    error.message,
                ));
            }
        };
        let Some(target) = target else {
            return Some(
                match serde_json::to_value(self.control_output_list_snapshot()) {
                    Ok(snapshot) => ControlResponse::success(request_id, snapshot),
                    Err(_) => output_mutation_rejection(
                        request_id,
                        ControlErrorCode::Internal,
                        "output snapshot serialization failed",
                    ),
                },
            );
        };
        self.enqueue_temporary_output_configuration(token, request_id, target);
        None
    }

    pub(super) fn direct_scanout_state(&self) -> FeatureState {
        crate::native_output::scanout::direct_scanout_feature_state(
            self.direct_scanout_preference.enabled(),
            self.head.scanout_destroyed,
            self.head
                .presented_planes
                .primary
                .is_some_and(PresentedPrimaryAssignment::is_direct),
            matches!(
                &*self.head.scanout,
                crate::native_output::scanout::NativeScanoutBackend::AtomicEglGbm(_)
            ),
            self.head.kms_commit_worker_transport
                == crate::native_output::kms_worker::KmsCommitWorkerTransport::Worker,
            self.head.kms_commit_worker.is_some(),
            self.head
                .kms_commit_worker
                .as_ref()
                .is_some_and(|worker| worker.fatal_reason().is_none()),
            self.session.permits_output(),
        )
    }

    fn control_output_snapshot(&self) -> OutputSnapshot {
        let direct_state = self.direct_scanout_state();
        OutputSnapshot {
            id: format!("output-{}", self.head.output_id.get()),
            name: self.head.output_capabilities.connector_name.clone(),
            make: None,
            model: None,
            serial: None,
            enabled: !self.head.scanout_destroyed,
            current_mode: (!self.head.scanout_destroyed).then_some(ModeSnapshot {
                id: self.head.target.mode_id,
                width: self.head.target.width,
                height: self.head.target.height,
                refresh_millihz: self.head.output_refresh_rate.refresh_millihz(),
            }),
            physical_size_mm: self.head.output_capabilities.physical_size_mm.clone(),
            configuration_generation: self.head.output_configuration_generation.get(),
            scale_milli: self.head.target.scale_milli,
            transform: self.head.target.transform,
            color_depth_bits: self.head.target.color_depth.bits(),
            mutation_capabilities: OutputMutationCapabilitiesSnapshot {
                mode_selection_supported: self.mode_selection_supported(),
                color_depth_bits: if self.mode_selection_supported() {
                    self.head
                        .scanout
                        .supported_color_depths()
                        .into_iter()
                        .map(OutputColorDepth::bits)
                        .collect()
                } else {
                    vec![self.head.target.color_depth.bits()]
                },
                scale: ScaleMutationCapabilitySnapshot {
                    supported: false,
                    min_milli: None,
                    max_milli: None,
                    values_milli: Vec::new(),
                },
                transform: TransformMutationCapabilitySnapshot {
                    supported: false,
                    transforms: Vec::new(),
                },
                enable_disable_supported: false,
                topology_supported: false,
                vrr_mutation_supported: false,
            },
            position: PositionSnapshot { x: 0, y: 0 },
            focused: true,
            backend: self.head.kms_backend.effective_kind().as_str().to_string(),
            vrr: FeatureStateSnapshot {
                state: runtime_vrr_feature_state(
                    self.head.kms_backend.atomic_vrr_capable(),
                    self.head
                        .confirmed_kms_presentation
                        .vrr_request_confirmed_for(self.head.output_epoch.get()),
                ),
            },
            direct_scanout: FeatureStateSnapshot {
                state: direct_state,
            },
            modes: self.head.output_capabilities.modes.clone(),
            modes_truncated: self.head.output_capabilities.modes_truncated,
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

#[cfg(test)]
mod cursor_doctor_tests {
    use super::cursor_configuration_doctor_severity;
    use oblivion_one::control_snapshots::{
        CursorAssetSource, CursorPersistenceSnapshot, DoctorSeverity,
    };

    #[test]
    fn cursor_configuration_doctor_matrix_preserves_healthy_fallbacks() {
        let cases = [
            (
                true,
                true,
                true,
                true,
                CursorPersistenceSnapshot::Missing,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Ok,
            ),
            (
                true,
                true,
                true,
                true,
                CursorPersistenceSnapshot::Saved,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Ok,
            ),
            (
                true,
                true,
                true,
                true,
                CursorPersistenceSnapshot::Invalid,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Warning,
            ),
            (
                true,
                true,
                true,
                false,
                CursorPersistenceSnapshot::Saved,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Warning,
            ),
            (
                true,
                false,
                true,
                true,
                CursorPersistenceSnapshot::Saved,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Ok,
            ),
            (
                true,
                false,
                false,
                true,
                CursorPersistenceSnapshot::Saved,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Error,
            ),
            (
                false,
                true,
                true,
                true,
                CursorPersistenceSnapshot::Saved,
                CursorAssetSource::SystemTheme,
                DoctorSeverity::Error,
            ),
            (
                true,
                true,
                true,
                true,
                CursorPersistenceSnapshot::Missing,
                CursorAssetSource::BuiltinFallback,
                DoctorSeverity::Warning,
            ),
        ];
        for (
            runtime_available,
            active_theme_available,
            software_fallback_available,
            active_matches_desired,
            persistence,
            asset_source,
            expected,
        ) in cases
        {
            assert_eq!(
                cursor_configuration_doctor_severity(
                    runtime_available,
                    active_theme_available,
                    software_fallback_available,
                    active_matches_desired,
                    persistence,
                    asset_source,
                ),
                expected,
            );
        }
    }
}

#[cfg(test)]
mod output_configuration_validation_tests {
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
}
