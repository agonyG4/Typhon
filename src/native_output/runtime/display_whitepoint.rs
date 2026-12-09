//! `display.whitepoint.*`: program the CRTC color transformation matrix.
//!
//! The set call publishes a new CTM blob that every following presentation
//! request carries (see `kms::color`) and asks for a frame so an idle desktop
//! picks it up. Callers that animate (True Tone mirroring) simply send a
//! stream of sets; each one costs one blob and one frame.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::*;
use oblivion_one::control::{
    ControlCommand, ControlError, ControlErrorCode, ControlRequest, ControlResponse,
};
use oblivion_one::control_snapshots::{DisplayNightShiftSnapshot, DisplayWhitepointSnapshot};
use oblivion_one::native::kms::{BlobId, color};

/// Retired blobs stay alive for a few updates: a presentation request built
/// just before a set may still name the previous ID when it reaches KMS.
const RETIRED_BLOB_DEPTH: usize = 4;

/// The two independent color layers whose gains multiply into the CTM: the
/// white point (True Tone and manual sets) and Night Shift warmth.
#[derive(Clone, Copy)]
struct ColorLayers {
    xy: (f64, f64),
    gains: [f64; 3],
    night_kelvin: Option<f64>,
    night_gains: [f64; 3],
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
    },
    live: None,
    retired: VecDeque::new(),
});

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
            || self.head.kms_backend.atomic().is_some_and(|atomic| atomic.supports_crtc_ctm()),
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

    pub(super) fn dispatch_display_night_shift_command(
        &mut self,
        command: ControlCommand,
        request: ControlRequest,
    ) -> ControlResponse {
        let Ok(args) = serde_json::from_value::<DisplayNightShiftSetArgs>(request.args) else {
            return invalid(request.id, "invalid_arguments");
        };
        let supported = self.head.modern_color.as_ref().map_or_else(
            || self.head.kms_backend.atomic().is_some_and(|atomic| atomic.supports_crtc_ctm()),
            |lifecycle| lifecycle.supports_common_ctm(),
        );
        if command == ControlCommand::DisplayNightShiftSet {
            let Some(target) = args.target() else {
                return invalid(request.id, "expected_kelvin_1900_to_6500_or_off");
            };
            let gains = match target {
                Some(kelvin) => {
                    let (x, y) = color::kelvin_to_xy(kelvin);
                    let Some(gains) = color::whitepoint_gains(x, y) else {
                        return invalid(request.id, "chromaticity_out_of_range");
                    };
                    gains
                }
                None => [1.0; 3],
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

    /// Update one color layer and program the combined CTM.
    fn apply_display_color(
        &mut self,
        update: impl FnOnce(&mut ColorLayers),
    ) -> Result<(), &'static str> {
        if let Some(lifecycle) = self.head.modern_color.as_mut() {
            if !self.session.permits_output()
                || self.head.atomic_commit_arbiter.pending_atomic_token().is_some()
            {
                return Err("modern_color_presentation_busy");
            }
            let worker = self.head.kms_commit_worker.as_ref().ok_or("modern_worker_unavailable")?;
            let mut layers = STATE.lock().unwrap_or_else(|p| p.into_inner()).layers;
            update(&mut layers);
            let combined = layers.combined_gains();
            let matrix = (!color::gains_are_identity(combined))
                .then(|| color::ctm_from_gains(combined));
            worker.with_idle_control_boundary(|| lifecycle.commit_common_ctm(matrix))
                .ok_or("modern_color_presentation_busy")?
                .map_err(|_| "modern_ctm_commit_failed")?;
            STATE.lock().unwrap_or_else(|p| p.into_inner()).layers = layers;
            self.server.note_output_color_change();
            self.queued_redraw_requested = true;
            return Ok(());
        }
        let atomic = self
            .head
            .kms_backend
            .atomic()
            .ok_or("atomic_backend_unavailable")?;
        let mut layers = STATE
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .layers;
        update(&mut layers);
        let combined = layers.combined_gains();
        let blob = if color::gains_are_identity(combined) {
            None
        } else {
            Some(
                atomic
                    .create_ctm_blob(&color::ctm_from_gains(combined))
                    .map_err(|_| "ctm_blob_creation_failed")?,
            )
        };
        let mut state = STATE.lock().unwrap_or_else(|poison| poison.into_inner());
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
        drop(state);
        // An idle desktop presents no frames, so a CTM that only rides on
        // presentation requests would wait for the next repaint. With nothing
        // queued or in flight, commit it on its own; otherwise the pending
        // presentation (or the one after it) carries it.
        let worker_idle = self.head.kms_commit_worker.as_ref().is_none_or(|worker| {
            worker.transport_idle()
        });
        let kms_idle = worker_idle
            && self
                .head
                .atomic_commit_arbiter
                .pending_atomic_token()
                .is_none();
        if kms_idle {
            if let Err(error) = atomic.commit_managed_crtc_ctm() {
                eprintln!("typhon whitepoint: idle CTM commit failed: {error}");
            }
        }
        self.server.note_output_color_change();
        self.queued_redraw_requested = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ColorLayers, DisplayNightShiftSetArgs, DisplayWhitepointSetArgs};
    use oblivion_one::native::kms::color;

    fn args(value: serde_json::Value) -> DisplayWhitepointSetArgs {
        serde_json::from_value(value).unwrap()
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
