//! Virtual resolution: compose the primary output at a size other than its
//! KMS mode and let the primary plane scale the frame onto the mode, the way
//! DSR/VSR render above the panel's native resolution.
//!
//! The composed size becomes the output's pixel size for everything above KMS
//! (scene, swapchain, clients, input, screencopy); only the atomic primary
//! plane geometry and the cursor-plane position see the mode size.
//!
//! Opt in with `TYPHON_VIRTUAL_RESOLUTION=<width>x<height>` (for example
//! `2560x1440` on a 1920x1080 mode). Scale factors outside
//! `[MIN_FACTOR, MAX_FACTOR]` per axis are refused.

use crate::native_output::output::NativeAppliedOutputConfiguration;
use oblivion_one::native::kms::KmsPolicy;

pub(super) const VIRTUAL_RESOLUTION_ENV: &str = "TYPHON_VIRTUAL_RESOLUTION";

/// Smallest composed/mode ratio per axis (render-scale below native).
const MIN_FACTOR: f64 = 0.5;
/// Largest composed/mode ratio per axis (2x supersampling).
const MAX_FACTOR: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VirtualResolutionError {
    Malformed,
    OutOfRange { width: u32, height: u32 },
}

impl std::fmt::Display for VirtualResolutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed => formatter.write_str("expected <width>x<height>"),
            Self::OutOfRange { width, height } => write!(
                formatter,
                "{width}x{height} is outside {MIN_FACTOR}x..{MAX_FACTOR}x of the mode"
            ),
        }
    }
}

/// Parses `<width>x<height>`.
pub(super) fn parse_virtual_resolution(value: &str) -> Result<(u32, u32), VirtualResolutionError> {
    let (width, height) = value
        .trim()
        .split_once(['x', 'X'])
        .ok_or(VirtualResolutionError::Malformed)?;
    let width = width
        .trim()
        .parse::<u32>()
        .map_err(|_| VirtualResolutionError::Malformed)?;
    let height = height
        .trim()
        .parse::<u32>()
        .map_err(|_| VirtualResolutionError::Malformed)?;
    if width == 0 || height == 0 {
        return Err(VirtualResolutionError::Malformed);
    }
    Ok((width, height))
}

/// Validates a composed size against the mode size.
pub(super) fn validate_virtual_resolution(
    requested: (u32, u32),
    mode: (u32, u32),
) -> Result<(u32, u32), VirtualResolutionError> {
    let in_range = |composed: u32, native: u32| {
        let factor = f64::from(composed) / f64::from(native.max(1));
        (MIN_FACTOR..=MAX_FACTOR).contains(&factor)
    };
    if in_range(requested.0, mode.0) && in_range(requested.1, mode.1) {
        Ok(requested)
    } else {
        Err(VirtualResolutionError::OutOfRange {
            width: requested.0,
            height: requested.1,
        })
    }
}

/// Applies the environment's virtual resolution to the startup target once
/// the device has accepted a scaled primary plane for it. A refused or
/// unavailable scaling leaves the target at its mode size, so a bad request
/// never costs the session.
pub(super) fn apply_virtual_resolution_from_env(
    kms_file: &std::fs::File,
    kms_policy: KmsPolicy,
    target: &mut NativeAppliedOutputConfiguration,
) -> Option<(u32, u32)> {
    let value = std::env::var(VIRTUAL_RESOLUTION_ENV).ok()?;
    if value.trim().is_empty() {
        return None;
    }
    let mut candidate = *target;
    let size = apply_virtual_resolution(&mut candidate, &value)?;
    if kms_policy == KmsPolicy::Legacy {
        eprintln!("native virtual resolution: refused; Legacy KMS cannot scale the primary plane");
        return None;
    }
    match qualify_primary_scaling(kms_file, &candidate) {
        Ok(()) => {
            println!(
                "native virtual resolution: composing {}x{} on a {}x{} mode",
                size.0, size.1, candidate.mode.hdisplay, candidate.mode.vdisplay
            );
            *target = candidate;
            Some(size)
        }
        Err(error) => {
            eprintln!(
                "native virtual resolution: device refused {}x{} primary scaling; using the mode size: {error}",
                size.0, size.1
            );
            None
        }
    }
}

/// TEST_ONLY the startup modeset with a scaled primary plane: a dumb
/// framebuffer of the composed size shown on the selected mode.
fn qualify_primary_scaling(
    kms_file: &std::fs::File,
    target: &NativeAppliedOutputConfiguration,
) -> Result<(), String> {
    use oblivion_one::native::kms::{ConnectorId, CrtcId, FramebufferId, KmsBackendSelection};
    use std::os::fd::AsFd;

    let connector = ConnectorId::new(target.connector_id).ok_or("connector ID is zero")?;
    let crtc = CrtcId::new(target.crtc_id).ok_or("CRTC ID is zero")?;
    let discovery = KmsBackendSelection::discover_atomic_pipeline(
        kms_file.as_fd(),
        connector,
        crtc,
        u32::from_le_bytes(*b"XR24"),
    )
    .map_err(|error| format!("atomic discovery: {error}"))?;
    let probe = crate::native_output::scanout::DumbFramebuffer::create(
        kms_file,
        target.width,
        target.height,
    )
    .map_err(|error| format!("probe framebuffer: {error}"))?;
    let framebuffer = FramebufferId::new(probe.fb_id).ok_or("probe framebuffer ID is zero")?;
    KmsBackendSelection::test_atomic_modeset_from_discovery(
        kms_file.as_fd(),
        &discovery,
        target.mode,
        target.width,
        target.height,
        framebuffer,
    )
    .map_err(|error| format!("TEST_ONLY: {error}"))
}

fn apply_virtual_resolution(
    target: &mut NativeAppliedOutputConfiguration,
    value: &str,
) -> Option<(u32, u32)> {
    let mode = (
        u32::from(target.mode.hdisplay),
        u32::from(target.mode.vdisplay),
    );
    match parse_virtual_resolution(value)
        .and_then(|requested| validate_virtual_resolution(requested, mode))
    {
        Ok(size) if size == mode => None,
        Ok((width, height)) => {
            target.width = width;
            target.height = height;
            Some((width, height))
        }
        Err(error) => {
            eprintln!(
                "native virtual resolution: ignoring {VIRTUAL_RESOLUTION_ENV}={value}: {error}"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_width_by_height() {
        assert_eq!(parse_virtual_resolution("2560x1440"), Ok((2560, 1440)));
        assert_eq!(parse_virtual_resolution(" 3840X2160 "), Ok((3840, 2160)));
        assert_eq!(
            parse_virtual_resolution("2560"),
            Err(VirtualResolutionError::Malformed)
        );
        assert_eq!(
            parse_virtual_resolution("0x1440"),
            Err(VirtualResolutionError::Malformed)
        );
        assert_eq!(
            parse_virtual_resolution("axb"),
            Err(VirtualResolutionError::Malformed)
        );
    }

    #[test]
    fn accepts_dsr_factors_and_refuses_extremes() {
        let mode = (1920, 1080);
        assert_eq!(
            validate_virtual_resolution((2560, 1440), mode),
            Ok((2560, 1440))
        );
        assert_eq!(
            validate_virtual_resolution((3840, 2160), mode),
            Ok((3840, 2160))
        );
        assert_eq!(
            validate_virtual_resolution((960, 540), mode),
            Ok((960, 540))
        );
        assert!(validate_virtual_resolution((3841, 2160), mode).is_err());
        assert!(validate_virtual_resolution((959, 1080), mode).is_err());
    }
}
