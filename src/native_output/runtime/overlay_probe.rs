//! Startup probe for hardware overlay planes.
//!
//! Multiplane scanout needs to know whether the device accepts a primary plane
//! plus an overlay plane (plus the cursor plane) in one atomic commit. The
//! probe only TEST_ONLYs a small dumb framebuffer on the first overlay plane;
//! it never commits and a failure is never fatal. The result is logged so a
//! live session shows what the hardware offers.

use std::os::fd::AsFd;

use oblivion_one::native::kms::{
    AtomicCursorVisualState, AtomicDiscovery, AtomicPlaneGeometry, FramebufferId,
    KmsBackendSelection,
};

use crate::native_output::{output::NativeAppliedOutputConfiguration, scanout::DumbFramebuffer};

/// Largest side of the probe overlay; a corner thumbnail is enough to prove
/// the plane combination without allocating a full-screen buffer.
const PROBE_MAX_WIDTH: u32 = 640;
const PROBE_MAX_HEIGHT: u32 = 360;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OverlayProbeOutcome {
    /// The pipeline exposes no overlay plane for this CRTC.
    NoOverlayPlane,
    /// The device accepted primary + overlay (+ cursor).
    Accepted { overlay_planes: usize },
    /// The device exists but refused the combination, or the probe buffer
    /// could not be created.
    Refused { overlay_planes: usize, reason: String },
}

impl OverlayProbeOutcome {
    pub(super) fn describe(&self) -> String {
        match self {
            Self::NoOverlayPlane => "no overlay plane for this CRTC".to_string(),
            Self::Accepted { overlay_planes } => {
                format!("{overlay_planes} overlay plane(s); primary+overlay TEST_ONLY accepted")
            }
            Self::Refused {
                overlay_planes,
                reason,
            } => format!("{overlay_planes} overlay plane(s); probe refused: {reason}"),
        }
    }
}

/// Probe size for a mode of `width` x `height`: a corner thumbnail.
pub(super) fn probe_size(width: u32, height: u32) -> (u32, u32) {
    (width.min(PROBE_MAX_WIDTH).max(1), height.min(PROBE_MAX_HEIGHT).max(1))
}

pub(super) fn probe_overlay_plane(
    kms_file: &std::fs::File,
    discovery: &AtomicDiscovery,
    target: &NativeAppliedOutputConfiguration,
    primary_framebuffer: FramebufferId,
    cursor: Option<&AtomicCursorVisualState>,
) -> OverlayProbeOutcome {
    let overlay_planes = discovery.pipeline.overlay_planes.len();
    if overlay_planes == 0 {
        return OverlayProbeOutcome::NoOverlayPlane;
    }
    let (width, height) = probe_size(target.width, target.height);
    let refuse = |reason: String| OverlayProbeOutcome::Refused {
        overlay_planes,
        reason,
    };
    let probe = match DumbFramebuffer::create(kms_file, width, height) {
        Ok(probe) => probe,
        Err(error) => return refuse(format!("probe framebuffer: {error}")),
    };
    let Some(overlay_framebuffer) = FramebufferId::new(probe.fb_id) else {
        return refuse("probe framebuffer ID is zero".to_string());
    };
    let geometry = match AtomicPlaneGeometry::fullscreen(width, height) {
        Ok(geometry) => geometry,
        Err(error) => return refuse(format!("probe geometry: {error}")),
    };
    match KmsBackendSelection::test_atomic_modeset_with_overlay_from_discovery(
        kms_file.as_fd(),
        discovery,
        target.mode,
        target.width,
        target.height,
        primary_framebuffer,
        cursor,
        overlay_framebuffer,
        geometry,
    ) {
        Ok(()) => OverlayProbeOutcome::Accepted { overlay_planes },
        Err(error) => refuse(format!("{error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_size_is_a_clamped_corner_thumbnail() {
        assert_eq!(probe_size(3840, 2160), (640, 360));
        assert_eq!(probe_size(320, 200), (320, 200));
        assert_eq!(probe_size(0, 0), (1, 1));
    }

    #[test]
    fn outcomes_describe_the_overlay_state() {
        assert_eq!(
            OverlayProbeOutcome::NoOverlayPlane.describe(),
            "no overlay plane for this CRTC"
        );
        assert!(
            OverlayProbeOutcome::Accepted { overlay_planes: 1 }
                .describe()
                .contains("accepted")
        );
        assert!(
            OverlayProbeOutcome::Refused {
                overlay_planes: 2,
                reason: "EINVAL".to_string()
            }
            .describe()
            .contains("refused: EINVAL")
        );
    }
}
