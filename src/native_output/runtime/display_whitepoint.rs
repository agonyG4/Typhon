//! `display.whitepoint.*`: program the CRTC color transformation matrix.
//!
//! A set qualifies and commits a candidate CTM at an idle KMS boundary.
//! Only confirmed color becomes the presentation authority. Callers retry
//! transient admission failures rather than publishing untested matrices.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::*;
use oblivion_one::control::{
    ControlCommand, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use oblivion_one::control_snapshots::{
    DisplayNightShiftSnapshot, DisplaySaturationSnapshot, DisplayWhitepointSnapshot,
};
use oblivion_one::display_saturation::{DisplaySaturationStore, valid_saturation};
use oblivion_one::native::kms::{AtomicKmsError, AtomicKmsErrorKind, BlobId, color};

/// Retired blobs stay alive for a few updates: a presentation request built
/// just before a set may still name the previous ID when it reaches KMS.
const RETIRED_BLOB_DEPTH: usize = 4;

// An IPC setter must not race a continuous stream of pageflips. Keep at
// most one waiter, with a bounded lifetime shorter than the daemon timeout.
const NIGHT_SHIFT_RETRY_NS: u64 = 5_000_000;
const NIGHT_SHIFT_TIMEOUT_NS: u64 = 500_000_000;

pub(super) struct PendingNightShift {
    token: ReactorToken,
    output_id: oblivion_one::core::OutputId,
    request: ControlRequest,
    retry_ns: u64,
    expires_ns: u64,
}

fn color_admission_busy(response: &ControlResponse) -> bool {
    response.error.as_ref().is_some_and(|error| matches!(
        error.detail.as_deref(),
        Some("color_presentation_busy" | "modern_color_presentation_busy")
    ))
}

/// The independent color layers programmed into the CTM: the white point
/// (True Tone and manual sets) and Night Shift warmth multiply as gains, then
/// saturation scales chroma.
#[derive(Clone, Copy)]
struct ColorLayers {
    xy: (f64, f64),
    gains: [f64; 3],
    night_kelvin: Option<f64>,
    night_gains: [f64; 3],
    saturation: f64,
}

impl ColorLayers {
    /// Gains programmed into the CTM: both layers multiplied, renormalized so
    /// the brightest channel stays at 1.
    fn combined_gains(&self) -> [f64; 3] {
        let mut gains = [0.0; 3];
        for channel in 0..3 {
            gains[channel] = self.gains[channel] * self.night_gains[channel];
        }
        let peak = gains.iter().copied().fold(0.0_f64, f64::max);
        if peak > 0.0 {
            gains.map(|gain| gain / peak)
        } else {
            [1.0; 3]
        }
    }
}

fn color_matrix(layers: ColorLayers) -> Option<[u64; 9]> {
    let gains = layers.combined_gains();
    (!(color::gains_are_identity(gains) && color::saturation_is_identity(layers.saturation)))
        .then(|| color::ctm_from_gains_and_saturation(gains, layers.saturation))
}

struct WhitepointState {
    layers: ColorLayers,
    live: Option<BlobId>,
    retired: VecDeque<BlobId>,
}

static STATE: Mutex<WhitepointState> = Mutex::new(WhitepointState {
    layers: ColorLayers {
        xy: color::D65_XY,
        gains: [1.0; 3],
        night_kelvin: None,
        night_gains: [1.0; 3],
        saturation: 1.0,
    },
    live: None,
    retired: VecDeque::new(),
});

fn optional_ctm_rejection(error: &AtomicKmsError) -> bool {
    matches!(
        error.kind,
        AtomicKmsErrorKind::BlobCreation | AtomicKmsErrorKind::MissingProperty
    ) || (matches!(
        error.kind,
        AtomicKmsErrorKind::TestOnlyRejected | AtomicKmsErrorKind::InitialCommitRejected
    ) && matches!(
        error.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSPC | libc::ERANGE)
    ))
}

fn commit_legacy_color_candidate(
    atomic: &oblivion_one::native::kms::DrmAtomicBackend,
    layers: ColorLayers,
    commit: impl FnOnce(Option<BlobId>) -> Result<(), AtomicKmsError>,
) -> Result<(), AtomicKmsError> {
    let blob = color_matrix(layers)
        .as_ref()
        .map(|matrix| atomic.create_ctm_blob(matrix))
        .transpose()?;
    if let Err(error) = commit(blob) {
        if let Some(blob) = blob {
            atomic.destroy_property_blob(blob);
        }
        return Err(error);
    }
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    color::set_managed_crtc_ctm(blob);
    if let Some(previous) = std::mem::replace(&mut state.live, blob) {
        state.retired.push_back(previous);
    }
    while state.retired.len() > RETIRED_BLOB_DEPTH {
        if let Some(stale) = state.retired.pop_front() {
            atomic.destroy_property_blob(stale);
        }
    }
    state.layers = layers;
    Ok(())
}

/// A startup CTM candidate lives on the selected DRM file. A failed test,
/// topology retry or bootstrap error revokes publication before dropping the
/// blob. Only a successful first modeset transfers ownership to STATE.
pub(super) struct StartupDisplayColor<'fd> {
    fd: std::os::fd::BorrowedFd<'fd>,
    layers: ColorLayers,
    blob: Option<BlobId>,
    adopted: bool,
}
impl<'fd> StartupDisplayColor<'fd> {
    pub(super) fn prepare(fd: std::os::fd::BorrowedFd<'fd>, greeter: bool) -> Option<Self> {
        let saturation = DisplaySaturationStore::startup_value(greeter);
        let config = if greeter {
            oblivion_one::night_shift::load_greeter()
        } else {
            oblivion_one::night_shift::load_config()
        };
        let target = config
            .and_then(|c| {
                oblivion_one::night_shift::target(&c, &oblivion_one::night_shift::local_time())
            })
            .unwrap_or_else(|error| {
                eprintln!("typhon night shift: startup policy unavailable: {error}");
                None
            });
        if saturation.is_none() && target.is_none() {
            return None;
        }
        let layers = startup_color_layers(saturation.unwrap_or(1.0), target);
        let combined = layers.combined_gains();
        let blob = if color::gains_are_identity(combined)
            && color::saturation_is_identity(layers.saturation)
        {
            None
        } else {
            let matrix = color::ctm_from_gains_and_saturation(combined, layers.saturation);
            let mut bytes = [0u8; 72];
            for (chunk, value) in bytes.chunks_exact_mut(8).zip(matrix) {
                chunk.copy_from_slice(&value.to_ne_bytes());
            }
            match drm_ffi::mode::create_property_blob(fd, &mut bytes)
                .ok()
                .and_then(|blob| BlobId::new(blob.blob_id))
            {
                Some(blob) => Some(blob),
                None => {
                    eprintln!("typhon display color: startup CTM blob creation failed");
                    return None;
                }
            }
        };
        color::set_managed_crtc_ctm(blob);
        Some(Self {
            fd,
            layers,
            blob,
            adopted: false,
        })
    }

    pub(super) fn adopt(mut self) {
        let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
        state.layers = self.layers;
        state.live = self.blob;
        self.adopted = true;
        eprintln!(
            "typhon display color: initial atomic commit saturation={} night_shift_kelvin={:?}",
            self.layers.saturation, self.layers.night_kelvin
        );
    }
}
impl Drop for StartupDisplayColor<'_> {
    fn drop(&mut self) {
        if !self.adopted {
            color::clear_managed_crtc_ctm();
            if let Some(blob) = self.blob {
                let _ = drm_ffi::mode::destroy_property_blob(self.fd, blob.get());
            }
        }
    }
}

fn startup_color_layers(saturation: f64, target: Option<f64>) -> ColorLayers {
    let (night_kelvin, night_gains) =
        night_shift_gains(target).map_or((None, [1.0; 3]), |gains| (target, gains));
    ColorLayers {
        xy: color::D65_XY,
        gains: [1.0; 3],
        saturation,
        night_kelvin,
        night_gains,
    }
}

fn night_shift_gains(target: Option<f64>) -> Option<[f64; 3]> {
    match target {
        Some(kelvin) if kelvin < 6500.0 => {
            let (x, y) = color::kelvin_to_xy(kelvin);
            color::whitepoint_gains(x, y)
        }
        _ => Some([1.0; 3]),
    }
}

/// Night Shift never cools the display and never goes below candle light.
const NIGHT_SHIFT_KELVIN_RANGE: std::ops::RangeInclusive<f64> = 1900.0..=6500.0;

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DisplayNightShiftSetArgs {
    kelvin: Option<f64>,
    #[serde(default)]
    off: bool,
}

impl DisplayNightShiftSetArgs {
    /// `Some(None)` turns Night Shift off, `Some(Some(K))` targets `K`.
    fn target(&self) -> Option<Option<f64>> {
        match (self.off, self.kelvin) {
            (true, None) => Some(None),
            (false, Some(kelvin)) if NIGHT_SHIFT_KELVIN_RANGE.contains(&kelvin) => {
                Some(Some(kelvin))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DisplaySaturationSetArgs {
    saturation: Option<f64>,
    #[serde(default)]
    reset: bool,
}

impl DisplaySaturationSetArgs {
    /// The factor to apply; `reset` means 1.0.
    fn target(&self) -> Option<f64> {
        match (self.reset, self.saturation) {
            (true, None) => Some(1.0),
            (false, Some(value)) => valid_saturation(value),
            _ => None,
        }
    }
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DisplayWhitepointSetArgs {
    x: Option<f64>,
    y: Option<f64>,
    kelvin: Option<f64>,
    #[serde(default)]
    reset: bool,
}

impl DisplayWhitepointSetArgs {
    /// Target chromaticity, or `None` for an invalid combination.
    fn target(&self) -> Option<(f64, f64)> {
        match (self.reset, self.x, self.y, self.kelvin) {
            (true, None, None, None) => Some(color::D65_XY),
            (false, Some(x), Some(y), None) => Some((x, y)),
            (false, None, None, Some(kelvin)) if (1000.0..=40000.0).contains(&kelvin) => {
                Some(color::kelvin_to_xy(kelvin))
            }
            _ => None,
        }
    }
}

fn invalid(request_id: u64, detail: &'static str) -> ControlResponse {
    ControlResponse::failure(
        request_id,
        ControlError::new(
            ControlErrorCode::InvalidArgument,
            "display white point was not applied",
        )
        .with_detail(detail),
    )
}

impl NativeRuntime {
    pub(super) fn dispatch_display_whitepoint_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        let Ok(args) = serde_json::from_value::<DisplayWhitepointSetArgs>(request.args) else {
            return invalid(request.id, "invalid_arguments");
        };
        let supported = self.head.modern_color.as_ref().map_or_else(
            || {
                self.head
                    .kms_backend
                    .atomic()
                    .is_some_and(|atomic| atomic.supports_crtc_ctm())
            },
            |lifecycle| lifecycle.supports_common_ctm(),
        );
        if command == ControlCommand::DisplayWhitepointSet {
            let Some((x, y)) = args.target() else {
                return invalid(request.id, "expected_xy_kelvin_or_reset");
            };
            let Some(gains) = color::whitepoint_gains(x, y) else {
                return invalid(request.id, "chromaticity_out_of_range");
            };
            if !supported {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::InvalidArgument,
                        "display white point was not applied",
                    )
                    .with_detail("crtc_ctm_unsupported"),
                );
            }
            if let Err(detail) = self.apply_display_color(|layers| {
                layers.xy = (x, y);
                layers.gains = gains;
            }) {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(
                        ControlErrorCode::Internal,
                        "display white point was not applied",
                    )
                    .with_detail(detail),
                );
            }
        } else if args.reset || args.x.is_some() || args.y.is_some() || args.kelvin.is_some() {
            return invalid(request.id, "get_takes_no_arguments");
        }
        let layers = STATE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .layers;
        let snapshot = DisplayWhitepointSnapshot {
            supported,
            managed: color::managed_crtc_ctm().is_some(),
            x: layers.xy.0,
            y: layers.xy.1,
            kelvin: color::xy_to_kelvin(layers.xy.0, layers.xy.1),
            gains: layers.gains,
        };
        match serde_json::to_value(snapshot) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "white point snapshot failed"),
            ),
        }
    }

    pub(super) fn dispatch_or_defer_night_shift(
        &mut self,
        token: ReactorToken,
        command: ControlCommand,
        request: ControlRequest,
    ) -> Option<ControlResponse> {
        if command != ControlCommand::DisplayNightShiftSet {
            return Some(self.dispatch_display_night_shift_command(command, request));
        }
        // Keep IPC bounded and ordered; the scheduler retries a rejected
        // concurrent request. Reads always report confirmed hardware state.
        if self.pending_night_shift.is_some() {
            return Some(ControlResponse::failure(request.id,
                ControlError::new(ControlErrorCode::Internal, "color update pending")
                    .with_detail("color_presentation_busy")));
        }
        let response = self.dispatch_display_night_shift_command(command, request.clone());
        if !color_admission_busy(&response) || !self.session.permits_output()
            || self.display_power.off() || !self.shutdown.is_running()
        {
            return Some(response);
        }
        let Ok(now_ns) = monotonic_now_ns() else { return Some(response); };
        self.pending_night_shift = Some(PendingNightShift {
            token, request,
            output_id: self.head.output_id,
            retry_ns: now_ns.saturating_add(NIGHT_SHIFT_RETRY_NS),
            expires_ns: now_ns.saturating_add(NIGHT_SHIFT_TIMEOUT_NS),
        });
        if self.arm_runtime_deadline().is_err() {
            self.pending_night_shift = None;
            return Some(response);
        }
        None
    }

    /// Let already admitted jobs retire before accepting another primary.
    /// An outstanding cursor sidecar may need its carrier to be admitted;
    /// never strand that ownership just to obtain a color boundary.
    pub(super) fn night_shift_draining(&self) -> bool {
        self.pending_night_shift.as_ref().is_some_and(|pending| {
            pending.output_id == self.head.output_id
                && !self.head.kms_commit_worker.as_ref().is_some_and(|worker| {
                    worker.pending_cursor_sidecar_id().is_some()
                })
        })
    }

    pub(super) fn pending_night_shift_deadline_ns(&self) -> Option<u64> {
        self.pending_night_shift.as_ref().map(|pending| pending.retry_ns.min(pending.expires_ns))
    }

    pub(super) fn service_pending_night_shift(&mut self) -> NativeResult<bool> {
        let Some(mut pending) = self.pending_night_shift.take() else { return Ok(false); };
        if !self.control_server.has_client(pending.token) { return Ok(false); }
        let now_ns = monotonic_now_ns()?;
        let response = if !self.session.permits_output() || self.display_power.off()
            || !self.shutdown.is_running() || now_ns >= pending.expires_ns
            || self.head.output_id != pending.output_id
        {
            ControlResponse::failure(pending.request.id,
                ControlError::new(ControlErrorCode::Internal, "color boundary unavailable")
                    .with_detail("color_presentation_busy"))
        } else {
            let response = self.dispatch_display_night_shift_command(
                ControlCommand::DisplayNightShiftSet, pending.request.clone());
            if color_admission_busy(&response) {
                pending.retry_ns = now_ns.saturating_add(NIGHT_SHIFT_RETRY_NS);
                self.pending_night_shift = Some(pending);
                return Ok(false);
            }
            response
        };
        let applied = response.ok;
        self.control_server.queue_response(&mut self.event_loop, pending.token, response)?;
        Ok(applied)
    }

    pub(super) fn dispatch_display_night_shift_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        let Ok(args) = serde_json::from_value::<DisplayNightShiftSetArgs>(request.args) else {
            return invalid(request.id, "invalid_arguments");
        };
        let supported = self.head.modern_color.as_ref().map_or_else(
            || {
                self.head
                    .kms_backend
                    .atomic()
                    .is_some_and(|atomic| atomic.supports_crtc_ctm())
            },
            |lifecycle| lifecycle.supports_common_ctm(),
        );
        if command == ControlCommand::DisplayNightShiftSet {
            let Some(target) = args.target() else {
                return invalid(request.id, "expected_kelvin_1900_to_6500_or_off");
            };
            let Some(gains) = night_shift_gains(target) else {
                return invalid(request.id, "chromaticity_out_of_range");
            };
            if !supported {
                return invalid(request.id, "crtc_ctm_unsupported");
            }
            if let Err(detail) = self.apply_display_color(|layers| {
                layers.night_kelvin = target;
                layers.night_gains = gains;
            }) {
                return ControlResponse::failure(
                    request.id,
                    ControlError::new(ControlErrorCode::Internal, "night shift was not applied")
                        .with_detail(detail),
                );
            }
        } else if args.off || args.kelvin.is_some() {
            return invalid(request.id, "get_takes_no_arguments");
        }
        let layers = STATE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .layers;
        let snapshot = DisplayNightShiftSnapshot {
            supported,
            active: layers.night_kelvin.is_some(),
            kelvin: layers.night_kelvin.unwrap_or(6500.0),
            gains: layers.night_gains,
        };
        match serde_json::to_value(snapshot) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "night shift snapshot failed"),
            ),
        }
    }

    pub(super) fn dispatch_display_saturation_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        let failure = |code, detail| {
            ControlResponse::failure(
                request.id,
                ControlError::new(code, "display saturation was not applied").with_detail(detail),
            )
        };
        let Ok(args) = serde_json::from_value::<DisplaySaturationSetArgs>(request.args) else {
            return failure(ControlErrorCode::InvalidArgument, "invalid_arguments");
        };
        let supported = self.head.modern_color.as_ref().map_or_else(
            || {
                self.head
                    .kms_backend
                    .atomic()
                    .is_some_and(|atomic| atomic.supports_crtc_ctm())
            },
            |lifecycle| lifecycle.supports_common_ctm(),
        );
        if command == ControlCommand::DisplaySaturationSet {
            let Some(saturation) = args.target() else {
                return failure(
                    ControlErrorCode::InvalidArgument,
                    "expected_saturation_0_to_2_or_reset",
                );
            };
            if !supported {
                return failure(ControlErrorCode::InvalidArgument, "crtc_ctm_unsupported");
            }
            if let Err(detail) = self.apply_display_color(|layers| layers.saturation = saturation) {
                return failure(ControlErrorCode::Internal, detail);
            }
            if let Err(error) = DisplaySaturationStore::from_environment().save(saturation) {
                eprintln!("typhon saturation: not saved: {error:?}");
            }
        } else if args.reset || args.saturation.is_some() {
            return failure(ControlErrorCode::InvalidArgument, "get_takes_no_arguments");
        }
        let saturation = STATE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .layers
            .saturation;
        let snapshot = DisplaySaturationSnapshot {
            supported,
            saturation,
            min: *color::SATURATION_RANGE.start(),
            max: *color::SATURATION_RANGE.end(),
        };
        match serde_json::to_value(snapshot) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => failure(ControlErrorCode::Internal, "snapshot_failed"),
        }
    }

    /// Reapply the saved saturation at startup. Nothing is touched (the
    /// driver keeps its CTM) unless a non-default factor was saved.
    pub(super) fn restore_display_saturation(&mut self) {
        let Some(saturation) = DisplaySaturationStore::startup_value(self.server.greeter_mode())
        else {
            return;
        };
        if color::managed_crtc_ctm().is_some()
            && STATE
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .layers
                .saturation
                == saturation
        {
            return;
        }
        if !self
            .head
            .kms_backend
            .atomic()
            .is_some_and(|atomic| atomic.supports_crtc_ctm())
        {
            return;
        }
        if let Err(detail) = self.apply_display_color(|layers| layers.saturation = saturation) {
            eprintln!("typhon saturation: saved value not restored: {detail}");
        }
    }

    fn arm_greeter_night_shift(&mut self, now_ns: u64, after: Option<std::time::Duration>) {
        if let Some((clock, _)) = self.greeter_night_shift_clock.as_ref() {
            if clock.arm(after).is_ok() {
                self.greeter_night_shift_deadline_ns = None;
                return;
            }
        }
        // A timerfd failure is nonfatal; retire its registration before
        // using the reactor's existing monotonic deadline as fallback.
        if let Some((clock, token)) = self.greeter_night_shift_clock.take() {
            let _ = self.event_loop.unregister(token);
            drop(clock);
        }
        self.greeter_night_shift_deadline_ns = after.map(|d| {
            now_ns.saturating_add(d.min(std::time::Duration::from_secs(60)).as_nanos() as u64)
        });
    }

    pub(super) fn observe_greeter_night_shift_clock(&mut self) {
        if let Some((clock, _)) = self.greeter_night_shift_clock.as_ref() {
            match clock.drain() {
                Ok(true) => self.greeter_night_shift_due = true,
                Ok(false) => {}
                Err(error) => {
                    eprintln!("typhon night shift clock: {error}");
                    if let Some((clock, token)) = self.greeter_night_shift_clock.take() {
                        let _ = self.event_loop.unregister(token);
                        drop(clock);
                    }
                    self.greeter_night_shift_due = true;
                }
            }
        }
    }

    pub(super) fn greeter_night_shift_ready(&self, now_ns: u64) -> bool {
        self.greeter_night_shift.is_some()
            && (self.greeter_night_shift_due
                || self
                    .greeter_night_shift_deadline_ns
                    .is_some_and(|deadline| deadline <= now_ns))
    }

    /// Greeter has no public control endpoint. Only its clock and lifecycle
    /// events can request a schedule update; no per-frame color calculation.
    pub(super) fn service_greeter_night_shift(&mut self, now_ns: u64) -> bool {
        if !self.server.greeter_mode()
            || !self.session.permits_output()
            || self.display_power.off()
            || !self.shutdown.is_running()
            || !self.greeter_night_shift_ready(now_ns)
        {
            return false;
        }
        self.greeter_night_shift_due = false;
        let Some(config) = self.greeter_night_shift.as_ref() else {
            return false;
        };
        let time = oblivion_one::night_shift::local_time();
        let next = oblivion_one::night_shift::next_change(config, &time);
        let target = match oblivion_one::night_shift::target(config, &time) {
            Ok(target) => target,
            Err(_) => None,
        };
        self.arm_greeter_night_shift(now_ns, next);
        if !self
            .head
            .kms_backend
            .atomic()
            .is_some_and(|a| a.supports_crtc_ctm())
        {
            return false;
        }
        if STATE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .layers
            .night_kelvin
            == target
        {
            return false;
        }
        let Some(gains) = night_shift_gains(target) else {
            return false;
        };
        if let Err(error) = self.apply_display_color(|layers| {
            layers.night_kelvin = target;
            layers.night_gains = gains;
        }) {
            // Busy is transient; a rejected matrix should not hammer KMS.
            let delay = if error == "color_presentation_busy"
                || error == "modern_color_presentation_busy"
            {
                std::time::Duration::from_millis(250)
            } else {
                eprintln!("typhon greeter night shift: {error}");
                std::time::Duration::from_secs(30)
            };
            self.arm_greeter_night_shift(now_ns, Some(delay));
            return false;
        }
        true
    }

    fn scheduled_color_for_wake(&self) -> Option<ColorLayers> {
        let config = if self.server.greeter_mode() {
            self.greeter_night_shift
                .clone()
                .or_else(|| oblivion_one::night_shift::load_greeter().ok())?
        } else {
            oblivion_one::night_shift::load_config().ok()?
        };
        let target =
            oblivion_one::night_shift::target(&config, &oblivion_one::night_shift::local_time())
                .ok()?;
        let mut layers = STATE.lock().unwrap_or_else(|p| p.into_inner()).layers;
        if layers.night_kelvin == target && color::managed_crtc_ctm().is_some() {
            return None;
        }
        layers.night_kelvin = target;
        layers.night_gains = night_shift_gains(target)?;
        Some(layers)
    }

    /// The inactive monitor gets the recomputed CTM in the same tested power
    /// transaction. Optional color rejection falls back to the prior CTM.
    pub(super) fn wake_display_with_scheduled_color(
        &mut self,
        reassert: bool,
    ) -> Option<Result<(), AtomicKmsError>> {
        let candidate = self.scheduled_color_for_wake();
        if let Some(lifecycle) = self.head.modern_color.as_mut() {
            let worker = self.head.kms_commit_worker.as_ref()?;
            worker.with_idle_control_boundary(|| {
                if let Some(layers) = candidate.filter(|_| lifecycle.supports_common_ctm()) {
                    match lifecycle.set_display_power_with_ctm(
                        true,
                        reassert,
                        Some(color_matrix(layers)),
                    ) {
                        Ok(()) => {
                            STATE.lock().unwrap_or_else(|p| p.into_inner()).layers = layers;
                            return Ok(());
                        }
                        Err(error) if optional_ctm_rejection(&error) => eprintln!(
                            "typhon DPMS: scheduled CTM rejected, preserving old color: {error}"
                        ),
                        Err(error) => return Err(error),
                    }
                }
                lifecycle.set_display_power(true, reassert)
            })
        } else {
            let atomic = self.head.kms_backend.atomic()?;
            let commit = || {
                if let Some(layers) = candidate.filter(|_| atomic.supports_crtc_ctm()) {
                    match commit_legacy_color_candidate(atomic, layers, |blob| {
                        if reassert {
                            atomic.recover_display_power_with_ctm(Some(blob))
                        } else {
                            atomic.set_display_power_with_ctm(true, Some(blob))
                        }
                    }) {
                        Ok(()) => return Ok(()),
                        Err(error) if optional_ctm_rejection(&error) => eprintln!(
                            "typhon DPMS: scheduled CTM rejected, preserving old color: {error}"
                        ),
                        Err(error) => return Err(error),
                    }
                }
                if reassert {
                    atomic.recover_display_power()
                } else {
                    atomic.set_display_power(true)
                }
            };
            if let Some(worker) = self.head.kms_commit_worker.as_ref() {
                worker.with_idle_control_boundary(commit)
            } else {
                Some(commit())
            }
        }
    }

    /// No worker owns the legacy recovery modeset: it is quiesced before this
    /// call. Qualify the candidate with the exact recovered framebuffer.
    pub(super) fn recover_legacy_with_scheduled_color(
        &self,
        framebuffer: FramebufferId,
        cursor: Option<&oblivion_one::native::kms::AtomicCursorVisualState>,
    ) -> Result<(), AtomicKmsError> {
        if let (Some(atomic), Some(layers)) = (
            self.head.kms_backend.atomic(),
            self.scheduled_color_for_wake(),
        ) {
            if atomic.supports_crtc_ctm() {
                match commit_legacy_color_candidate(atomic, layers, |blob| {
                    atomic.recover_with_cursor_and_ctm(framebuffer, cursor, Some(blob))
                }) {
                    Ok(()) => return Ok(()),
                    Err(error) if optional_ctm_rejection(&error) => eprintln!(
                        "typhon resume: scheduled CTM rejected, preserving old color: {error}"
                    ),
                    Err(error) => return Err(error),
                }
            }
        }
        self.head
            .kms_backend
            .recover_with_cursor(framebuffer, cursor)
    }

    /// Update one color layer and program the combined CTM.
    fn apply_display_color(
        &mut self,
        update: impl FnOnce(&mut ColorLayers),
    ) -> Result<(), &'static str> {
        if let Some(lifecycle) = self.head.modern_color.as_mut() {
            if !self.session.permits_output()
                || self
                    .head
                    .atomic_commit_arbiter
                    .pending_atomic_token()
                    .is_some()
            {
                return Err("modern_color_presentation_busy");
            }
            let worker = self
                .head
                .kms_commit_worker
                .as_ref()
                .ok_or("modern_worker_unavailable")?;
            let mut layers = STATE.lock().unwrap_or_else(|p| p.into_inner()).layers;
            update(&mut layers);
            let matrix = color_matrix(layers);
            worker
                .with_idle_control_boundary(|| lifecycle.commit_common_ctm(matrix))
                .ok_or("modern_color_presentation_busy")?
                .map_err(|_| "modern_ctm_commit_failed")?;
            STATE.lock().unwrap_or_else(|p| p.into_inner()).layers = layers;
            self.server.note_output_color_change();
            self.queued_redraw_requested = true;
            return Ok(());
        }
        if !self.session.permits_output()
            || self.display_power.off()
            || self
                .head
                .atomic_commit_arbiter
                .pending_atomic_token()
                .is_some()
            || self.head.scanout.page_flip_pending()
        {
            return Err("color_presentation_busy");
        }
        let atomic = self
            .head
            .kms_backend
            .atomic()
            .ok_or("atomic_backend_unavailable")?;
        let mut layers = STATE.lock().unwrap_or_else(|p| p.into_inner()).layers;
        update(&mut layers);
        let commit = || {
            commit_legacy_color_candidate(atomic, layers, |blob| {
                atomic.commit_candidate_crtc_ctm(blob)
            })
            .map_err(|error| {
                eprintln!("typhon display color: candidate rejected: {error}");
                "ctm_candidate_commit_failed"
            })
        };
        if let Some(worker) = self.head.kms_commit_worker.as_ref() {
            worker
                .with_idle_control_boundary(commit)
                .ok_or("color_presentation_busy")??;
        } else {
            commit()?;
        }
        self.server.note_output_color_change();
        self.queued_redraw_requested = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ColorLayers, DisplayNightShiftSetArgs, DisplaySaturationSetArgs, DisplayWhitepointSetArgs,
    };
    use oblivion_one::native::kms::color;

    fn args(value: serde_json::Value) -> DisplayWhitepointSetArgs {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_transient_color_admission_errors_are_deferred() {
        use oblivion_one::control::{ControlError, ControlErrorCode, ControlResponse};
        for detail in ["color_presentation_busy", "modern_color_presentation_busy",
            "ctm_candidate_commit_failed", "modern_ctm_commit_failed", "crtc_ctm_unsupported"] {
            let response = ControlResponse::failure(1,
                ControlError::new(ControlErrorCode::Internal, "test").with_detail(detail));
            assert_eq!(super::color_admission_busy(&response),
                matches!(detail, "color_presentation_busy" | "modern_color_presentation_busy"));
        }
        assert!(!super::color_admission_busy(&ControlResponse::success(1, serde_json::json!({}))));
    }

    #[test]
    fn neutral_night_shift_is_exactly_identity() {
        assert_eq!(super::night_shift_gains(Some(6500.0)), Some([1.0; 3]));
    }

    #[test]
    fn optional_ctm_never_masks_device_or_session_failure() {
        for kind in [
            super::AtomicKmsErrorKind::DeviceLost,
            super::AtomicKmsErrorKind::PermissionOrSession,
            super::AtomicKmsErrorKind::Busy,
        ] {
            assert!(!super::optional_ctm_rejection(&super::AtomicKmsError::new(
                kind, "test"
            )));
        }
        assert!(super::optional_ctm_rejection(&super::AtomicKmsError::new(
            super::AtomicKmsErrorKind::BlobCreation,
            "test"
        )));
    }

    #[test]
    fn startup_combines_saturation_with_current_night_temperature() {
        use oblivion_one::night_shift::{Config, LocalTime, target};
        let config = Config {
            enabled: true,
            kelvin: 4904.0,
            ..Config::default()
        };
        let at = |hour: f64| LocalTime {
            minute_of_day: hour * 60.0,
            day_of_year: 345,
            utc_offset_minutes: -180.0,
        };
        let night = super::startup_color_layers(1.95, target(&config, &at(23.0)).unwrap());
        let day = super::startup_color_layers(1.95, target(&config, &at(12.0)).unwrap());
        assert_eq!(night.night_kelvin, Some(4900.0));
        assert_eq!(night.saturation, 1.95);
        assert!(night.combined_gains()[2] < night.combined_gains()[0]);
        assert_eq!(day.night_kelvin, None);
        assert!(color::gains_are_identity(day.combined_gains()));
        assert_ne!(
            color::ctm_from_gains_and_saturation(night.combined_gains(), night.saturation),
            color::ctm_from_gains_and_saturation(day.combined_gains(), day.saturation)
        );
    }

    #[test]
    fn night_shift_target_is_bounded_and_exclusive() {
        let night = |value: serde_json::Value| -> DisplayNightShiftSetArgs {
            serde_json::from_value(value).unwrap()
        };
        assert_eq!(night(serde_json::json!({"off": true})).target(), Some(None));
        assert_eq!(
            night(serde_json::json!({"kelvin": 3400.0})).target(),
            Some(Some(3400.0))
        );
        assert!(
            night(serde_json::json!({"kelvin": 7000.0}))
                .target()
                .is_none()
        );
        assert!(
            night(serde_json::json!({"kelvin": 1000.0}))
                .target()
                .is_none()
        );
        assert!(
            night(serde_json::json!({"kelvin": 3400.0, "off": true}))
                .target()
                .is_none()
        );
        assert!(night(serde_json::json!({})).target().is_none());
    }

    #[test]
    fn night_shift_multiplies_into_the_white_point_and_stays_normalized() {
        let (x, y) = color::kelvin_to_xy(3400.0);
        let warm = color::whitepoint_gains(x, y).unwrap();
        let identity = ColorLayers {
            xy: color::D65_XY,
            gains: [1.0; 3],
            night_kelvin: None,
            night_gains: [1.0; 3],
            saturation: 1.0,
        };
        assert!(color::gains_are_identity(identity.combined_gains()));
        let tinted = ColorLayers {
            night_kelvin: Some(3400.0),
            night_gains: warm,
            ..identity
        };
        let combined = tinted.combined_gains();
        assert!((combined.iter().copied().fold(0.0_f64, f64::max) - 1.0).abs() < 1e-9);
        assert!(combined[2] < combined[0]);
        // A cool white point under Night Shift never exceeds full scale.
        let (cx, cy) = color::kelvin_to_xy(9000.0);
        let both = ColorLayers {
            gains: color::whitepoint_gains(cx, cy).unwrap(),
            ..tinted
        };
        assert!(
            both.combined_gains()
                .iter()
                .all(|gain| *gain <= 1.0 + 1e-12)
        );
    }

    #[test]
    fn saturation_target_is_bounded_and_exclusive() {
        let set = |value: serde_json::Value| -> Option<f64> {
            serde_json::from_value::<DisplaySaturationSetArgs>(value)
                .unwrap()
                .target()
        };
        assert_eq!(set(serde_json::json!({"saturation": 1.4})), Some(1.4));
        assert_eq!(set(serde_json::json!({"reset": true})), Some(1.0));
        assert_eq!(set(serde_json::json!({"saturation": 2.5})), None);
        assert_eq!(
            set(serde_json::json!({"saturation": 1.0, "reset": true})),
            None
        );
        assert_eq!(set(serde_json::json!({})), None);
    }

    #[test]
    fn set_accepts_exactly_one_target_form() {
        assert!(
            args(serde_json::json!({"x": 0.32, "y": 0.33}))
                .target()
                .is_some()
        );
        assert!(
            args(serde_json::json!({"kelvin": 5000.0}))
                .target()
                .is_some()
        );
        assert!(args(serde_json::json!({"reset": true})).target().is_some());
        assert!(args(serde_json::json!({"x": 0.32})).target().is_none());
        assert!(
            args(serde_json::json!({"kelvin": 5000.0, "x": 0.3, "y": 0.3}))
                .target()
                .is_none()
        );
        assert!(
            args(serde_json::json!({"kelvin": 100.0}))
                .target()
                .is_none()
        );
        assert!(args(serde_json::json!({})).target().is_none());
    }
}
