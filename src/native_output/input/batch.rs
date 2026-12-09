use super::*;

pub(crate) const NATIVE_INPUT_DRAIN_BUDGET: usize = 256;

#[derive(Debug)]
pub(crate) struct NativeInputBatch {
    pub(crate) raw: Vec<NativeHardwareInputEvent>,
    pub(crate) coalesced: Vec<NativeHardwareInputEvent>,
    /// The bounded drain stopped before the backend reported exhaustion.
    pub(crate) budget_exhausted: bool,
    // A threaded backend may prepare exactly the same semantic chunk before
    // handing it to the reactor. Raw events remain available for telemetry.
    pub(super) coalesced_prepared: bool,
    pub(crate) motion_preview: Option<MotionPreview>,
}

impl Default for NativeInputBatch {
    fn default() -> Self {
        Self {
            raw: Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET),
            coalesced: Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET),
            budget_exhausted: false,
            coalesced_prepared: false,
            motion_preview: None,
        }
    }
}

impl NativeInputBatch {
    /// Discard the entire semantic chunk, including transport metadata.
    /// Preserve allocated storage for the next hardware acquisition.
    pub(crate) fn reset(&mut self) {
        self.raw.clear();
        self.coalesced.clear();
        self.budget_exhausted = false;
        self.coalesced_prepared = false;
        self.motion_preview = None;
    }

    pub(crate) fn coalesce_pointer_motion_events(&mut self) {
        if std::mem::take(&mut self.coalesced_prepared) {
            self.raw.clear();
            return;
        }
        coalesce_motion_chunk(self.raw.drain(..), &mut self.coalesced);
    }
}

/// Pure transport preparation. Never merge across a chunk or a non-motion
/// event: the reactor still owns focus, constraints and event application.
pub(super) fn coalesce_motion_chunk(
    events: impl IntoIterator<Item = NativeHardwareInputEvent>,
    coalesced: &mut Vec<NativeHardwareInputEvent>,
) {
    coalesced.clear();
    let mut pending_motion = None;
    for event in events {
        match event {
            NativeHardwareInputEvent::PointerMotion(sample) => match pending_motion {
                Some(PendingPointerMotion::Sample(pending_sample)) => {
                    if let Some(coalesced_sample) = pending_sample.coalesce(sample) {
                        pending_motion = Some(PendingPointerMotion::Sample(coalesced_sample));
                    } else {
                        flush_pending_pointer_motion(
                            coalesced,
                            PendingPointerMotion::Sample(pending_sample),
                        );
                        pending_motion = Some(PendingPointerMotion::Sample(sample));
                    }
                }
                None => pending_motion = Some(PendingPointerMotion::Sample(sample)),
            },
            event => {
                if let Some(pending) = pending_motion.take() {
                    flush_pending_pointer_motion(coalesced, pending);
                }
                coalesced.push(event);
            }
        }
    }
    if let Some(pending) = pending_motion {
        flush_pending_pointer_motion(coalesced, pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discarded_input_batch_cannot_reuse_prepared_metadata() {
        let mut batch = NativeInputBatch::default();
        batch.coalesced_prepared = true;
        batch.budget_exhausted = true;
        let capacity = batch.coalesced.capacity();
        batch.reset();
        assert!(!batch.coalesced_prepared);
        assert!(!batch.budget_exhausted);
        assert!(batch.motion_preview.is_none());
        assert!(batch.raw.is_empty() && batch.coalesced.is_empty());
        assert_eq!(batch.coalesced.capacity(), capacity);
    }

    #[test]
    fn warm_batches_retain_raw_and_coalesced_capacity() {
        let mut batch = NativeInputBatch::default();
        batch.raw.reserve(8);
        batch.coalesced.reserve(8);
        let raw_capacity = batch.raw.capacity();
        let coalesced_capacity = batch.coalesced.capacity();
        batch.raw.clear();
        batch.coalesced.clear();
        assert_eq!(batch.raw.capacity(), raw_capacity);
        assert_eq!(batch.coalesced.capacity(), coalesced_capacity);
    }

    #[test]
    fn keyboard_source_events_flush_pointer_motion_without_coalescing() {
        let device = KeyboardDeviceId::from_raw(1).unwrap();
        let key = NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
            device,
            code: KEY_Q,
            pressed: true,
        });
        let removed =
            NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::SourceRemoved { device });
        let motion = |timestamp_usec, dx| {
            NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
                timestamp_usec,
                RelativeMotion::accelerated_only(dx, 0.0),
            ))
        };
        let mut batch = NativeInputBatch {
            raw: vec![motion(1, 1.0), key, motion(2, 2.0), removed, motion(3, 3.0)],
            ..NativeInputBatch::default()
        };

        batch.coalesce_pointer_motion_events();

        assert_eq!(
            batch.coalesced,
            vec![motion(1, 1.0), key, motion(2, 2.0), removed, motion(3, 3.0)]
        );
    }

    #[test]
    fn super_pointer_button_and_release_keep_materialized_order() {
        let device = KeyboardDeviceId::from_raw(1).unwrap();
        let meta_press = NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
            device,
            code: KEY_LEFTMETA,
            pressed: true,
        });
        let pointer_motion = NativeHardwareInputEvent::PointerMotion(
            PointerMotionSample::relative(10, RelativeMotion::accelerated_only(1.0, 0.0)),
        );
        let button_press = NativeHardwareInputEvent::PointerButton {
            button: u32::from(BTN_LEFT),
            pressed: true,
        };
        let meta_release = NativeHardwareInputEvent::Keyboard(NativeKeyboardInputEvent::Key {
            device,
            code: KEY_LEFTMETA,
            pressed: false,
        });
        let mut batch = NativeInputBatch {
            raw: vec![meta_press, pointer_motion, button_press, meta_release],
            ..NativeInputBatch::default()
        };

        batch.coalesce_pointer_motion_events();

        assert_eq!(
            batch.coalesced,
            vec![meta_press, pointer_motion, button_press, meta_release]
        );
    }
}
