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
use oblivion_one::control_snapshots::DisplayWhitepointSnapshot;
use oblivion_one::native::kms::{BlobId, color};

/// Retired blobs stay alive for a few updates: a presentation request built
/// just before a set may still name the previous ID when it reaches KMS.
const RETIRED_BLOB_DEPTH: usize = 4;

struct WhitepointState {
    xy: (f64, f64),
    gains: [f64; 3],
    live: Option<BlobId>,
    retired: VecDeque<BlobId>,
}

static STATE: Mutex<WhitepointState> = Mutex::new(WhitepointState {
    xy: color::D65_XY,
    gains: [1.0; 3],
    live: None,
    retired: VecDeque::new(),
});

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
        let supported = self
            .head
            .kms_backend
            .atomic()
            .is_some_and(|atomic| atomic.supports_crtc_ctm());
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
            if let Err(detail) = self.apply_display_whitepoint((x, y), gains) {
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
        let state = STATE.lock().unwrap_or_else(|poison| poison.into_inner());
        let snapshot = DisplayWhitepointSnapshot {
            supported,
            managed: color::managed_crtc_ctm().is_some(),
            x: state.xy.0,
            y: state.xy.1,
            kelvin: color::xy_to_kelvin(state.xy.0, state.xy.1),
            gains: state.gains,
        };
        match serde_json::to_value(snapshot) {
            Ok(result) => ControlResponse::success(request.id, result),
            Err(_) => ControlResponse::failure(
                request.id,
                ControlError::new(ControlErrorCode::Internal, "white point snapshot failed"),
            ),
        }
    }

    fn apply_display_whitepoint(
        &mut self,
        xy: (f64, f64),
        gains: [f64; 3],
    ) -> Result<(), &'static str> {
        let atomic = self
            .head
            .kms_backend
            .atomic()
            .ok_or("atomic_backend_unavailable")?;
        let blob = if color::gains_are_identity(gains) {
            None
        } else {
            Some(
                atomic
                    .create_ctm_blob(&color::ctm_from_gains(gains))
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
        state.xy = xy;
        state.gains = gains;
        drop(state);
        // An idle desktop presents no frames, so a CTM that only rides on
        // presentation requests would wait for the next repaint. With nothing
        // queued or in flight, commit it on its own; otherwise the pending
        // presentation (or the one after it) carries it.
        let worker_idle = self.head.kms_commit_worker.as_ref().is_none_or(|worker| {
            worker.queue_depth() == 0 && !worker.submission_active() && !worker.inflight()
        });
        let kms_idle =
            worker_idle && self.head.atomic_commit_arbiter.pending_atomic_token().is_none();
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
    use super::DisplayWhitepointSetArgs;

    fn args(value: serde_json::Value) -> DisplayWhitepointSetArgs {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn set_accepts_exactly_one_target_form() {
        assert!(args(serde_json::json!({"x": 0.32, "y": 0.33})).target().is_some());
        assert!(args(serde_json::json!({"kelvin": 5000.0})).target().is_some());
        assert!(args(serde_json::json!({"reset": true})).target().is_some());
        assert!(args(serde_json::json!({"x": 0.32})).target().is_none());
        assert!(args(serde_json::json!({"kelvin": 5000.0, "x": 0.3, "y": 0.3})).target().is_none());
        assert!(args(serde_json::json!({"kelvin": 100.0})).target().is_none());
        assert!(args(serde_json::json!({})).target().is_none());
    }
}
