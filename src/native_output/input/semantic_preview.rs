//! Observational preview only. Never changes logical input or KMS ownership.
use super::{NativeHardwareInputEvent, PointerMotionSample};
use oblivion_one::compositor::SemanticMotionRegion;

#[derive(Debug, Clone, Copy)]
pub(crate) struct MotionPreviewGrant {
    pub(crate) region: SemanticMotionRegion,
    pub(crate) origin: (f64, f64),
    pub(crate) output_extent: (u32, u32),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct MotionPreview {
    pub(crate) grant: MotionPreviewGrant,
    pub(crate) position: (f64, f64),
    pub(crate) timestamp_usec: u64,
    pub(crate) published_to_kms: bool,
}

impl MotionPreviewGrant {
    pub(super) fn preview(
        self,
        raw: &[NativeHardwareInputEvent],
        coalesced: &[NativeHardwareInputEvent],
        more: bool,
    ) -> Option<MotionPreview> {
        if more {
            return None;
        }
        let inside = |(x, y): (f64, f64)| {
            self.region.contains((x, y))
                && x > 0.0
                && y > 0.0
                && x < f64::from(self.output_extent.0.saturating_sub(1))
                && y < f64::from(self.output_extent.1.saturating_sub(1))
        };
        let (position, timestamp_usec) = preview_position(self.origin, raw, coalesced, inside)?;
        Some(MotionPreview {
            grant: self,
            position,
            timestamp_usec,
            published_to_kms: false,
        })
    }
}

fn relative(event: &NativeHardwareInputEvent) -> Option<(f64, f64, u64)> {
    let NativeHardwareInputEvent::PointerMotion(PointerMotionSample {
        absolute: None,
        relative: Some(delta),
        timestamp_usec,
    }) = event
    else {
        return None;
    };
    if ![
        delta.dx,
        delta.dy,
        delta.dx_unaccelerated,
        delta.dy_unaccelerated,
    ]
    .into_iter()
    .all(f64::is_finite)
    {
        return None;
    }
    Some((delta.dx, delta.dy, *timestamp_usec))
}

fn preview_position(
    origin: (f64, f64),
    raw: &[NativeHardwareInputEvent],
    coalesced: &[NativeHardwareInputEvent],
    inside: impl Fn((f64, f64)) -> bool,
) -> Option<((f64, f64), u64)> {
    if !inside(origin) || raw.is_empty() {
        return None;
    }
    // Validate every intermediate raw sample, not merely the net displacement.
    let mut point = origin;
    for event in raw {
        let (dx, dy, _) = relative(event)?;
        point = (point.0 + dx, point.1 + dy);
        if !inside(point) {
            return None;
        }
    }
    // Match the reactor's arithmetic exactly: it adds the coalesced delta once.
    let [event] = coalesced else {
        return None;
    };
    let (dx, dy, timestamp) = relative(event)?;
    let position = (origin.0 + dx, origin.1 + dy);
    inside(position).then_some((position, timestamp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::RelativeMotion;
    fn motion(t: u64, dx: f64) -> NativeHardwareInputEvent {
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            t,
            RelativeMotion::accelerated_only(dx, 0.0),
        ))
    }
    fn inside((x, y): (f64, f64)) -> bool {
        x > 0.0 && x < 100.0 && y > 0.0 && y < 100.0
    }
    #[test]
    fn semantic_preview_matches_coalesced_arithmetic() {
        assert_eq!(
            preview_position(
                (50.0, 50.0),
                &[motion(1, 3.0), motion(2, 4.0)],
                &[motion(2, 7.0)],
                inside
            ),
            Some(((57.0, 50.0), 2))
        );
    }
    #[test]
    fn semantic_preview_rejects_boundary_excursions_and_barriers() {
        assert!(
            preview_position(
                (50.0, 50.0),
                &[motion(1, 60.0), motion(2, -60.0)],
                &[motion(2, 0.0)],
                inside
            )
            .is_none()
        );
        assert!(
            preview_position(
                (50.0, 50.0),
                &[
                    motion(1, 1.0),
                    NativeHardwareInputEvent::PointerButton {
                        button: 272,
                        pressed: true
                    }
                ],
                &[motion(1, 1.0)],
                inside
            )
            .is_none()
        );
        assert!(
            preview_position(
                (50.0, 50.0),
                &[motion(1, f64::NAN)],
                &[motion(1, f64::NAN)],
                inside
            )
            .is_none()
        );
        assert!(
            preview_position(
                (50.0, 50.0),
                &[NativeHardwareInputEvent::PointerMotion(
                    PointerMotionSample::absolute(1, 0.5, 0.5)
                )],
                &[motion(1, 0.0)],
                inside
            )
            .is_none()
        );
    }
}
