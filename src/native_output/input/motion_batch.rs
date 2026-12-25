//! Groups bare pointer motion before it reaches the reactor.
//!
//! A 1000 Hz mouse wakes the reactor for every report, several times per
//! refresh. With batching on, the acquisition thread delivers the first motion
//! at once and holds the rest for part of a refresh. Anything that is not bare
//! motion releases what is held, in order.
use super::*;
use std::sync::{
    OnceLock,
    atomic::{AtomicU8, Ordering},
};

/// How often held motion is delivered. Off until the effect on cursor latency
/// has been measured on a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum PointerMotionBatching {
    Off = 0,
    /// Twice per refresh.
    Half = 1,
    /// Once per refresh.
    Frame = 2,
}

impl PointerMotionBatching {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "off" => Some(Self::Off),
            "half" => Some(Self::Half),
            "frame" => Some(Self::Frame),
            _ => None,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Half => "half",
            Self::Frame => "frame",
        }
    }

    /// Zero means motion is never held.
    pub(crate) const fn hold_ns(self, refresh_ns: u64) -> u64 {
        match self {
            Self::Off => 0,
            Self::Half => refresh_ns / 2,
            Self::Frame => refresh_ns,
        }
    }
}

fn policy() -> &'static AtomicU8 {
    static POLICY: OnceLock<AtomicU8> = OnceLock::new();
    POLICY.get_or_init(|| {
        let initial = std::env::var("TYPHON_POINTER_MOTION_BATCH")
            .ok()
            .and_then(|value| PointerMotionBatching::parse(&value))
            .unwrap_or(PointerMotionBatching::Off);
        AtomicU8::new(initial as u8)
    })
}

pub(crate) fn pointer_motion_batching() -> PointerMotionBatching {
    match policy().load(Ordering::Relaxed) {
        1 => PointerMotionBatching::Half,
        2 => PointerMotionBatching::Frame,
        _ => PointerMotionBatching::Off,
    }
}

pub(crate) fn set_pointer_motion_batching(batching: PointerMotionBatching) {
    policy().store(batching as u8, Ordering::Relaxed);
}

/// Motion the acquisition thread has read but not delivered yet.
pub(super) struct MotionHold {
    held: Vec<NativeHardwareInputEvent>,
    last_release_ns: Option<u64>,
}

impl MotionHold {
    pub(super) fn new() -> Self {
        Self {
            held: Vec::with_capacity(NATIVE_INPUT_DRAIN_BUDGET),
            last_release_ns: None,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.held.clear();
        self.last_release_ns = None;
    }

    /// Put anything held in front of `events` and decide whether the result
    /// goes out now. When it does not, `events` comes back empty.
    pub(super) fn admit(
        &mut self,
        events: &mut Vec<NativeHardwareInputEvent>,
        more: bool,
        hold_ns: u64,
        now_ns: u64,
    ) -> bool {
        if !self.held.is_empty() {
            self.held.append(events);
            std::mem::swap(&mut self.held, events);
        }
        let holdable = !more
            && !events.is_empty()
            && events.len() < NATIVE_INPUT_DRAIN_BUDGET / 2
            && events
                .iter()
                .all(|event| matches!(event, NativeHardwareInputEvent::PointerMotion(_)));
        if holdable && !self.interval_elapsed(hold_ns, now_ns) {
            std::mem::swap(&mut self.held, events);
            return false;
        }
        self.last_release_ns = Some(now_ns);
        true
    }

    /// Move held motion into the empty `events` once its interval has passed.
    pub(super) fn release_due(&mut self, events: &mut Vec<NativeHardwareInputEvent>, now_ns: u64) {
        std::mem::swap(&mut self.held, events);
        self.last_release_ns = Some(now_ns);
    }

    pub(super) fn due(&self, hold_ns: u64, now_ns: u64) -> bool {
        !self.held.is_empty() && self.interval_elapsed(hold_ns, now_ns)
    }

    /// Time left before held motion must go out; `None` when nothing is held.
    pub(super) fn remaining_ns(&self, hold_ns: u64, now_ns: u64) -> Option<u64> {
        if self.held.is_empty() {
            return None;
        }
        let elapsed = now_ns.saturating_sub(self.last_release_ns.unwrap_or(0));
        Some(hold_ns.saturating_sub(elapsed))
    }

    fn interval_elapsed(&self, hold_ns: u64, now_ns: u64) -> bool {
        self.last_release_ns
            .is_none_or(|last| now_ns.saturating_sub(last) >= hold_ns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOLD: u64 = 3_000_000;

    fn motion(timestamp: u64, dx: f64) -> NativeHardwareInputEvent {
        NativeHardwareInputEvent::PointerMotion(PointerMotionSample::relative(
            timestamp,
            RelativeMotion::accelerated_only(dx, 0.0),
        ))
    }

    const BUTTON: NativeHardwareInputEvent = NativeHardwareInputEvent::PointerButton {
        button: 272,
        pressed: true,
    };

    #[test]
    fn first_motion_is_immediate_and_the_rest_waits_for_the_interval() {
        let mut hold = MotionHold::new();
        let start = 100_000_000;
        assert!(hold.admit(&mut vec![motion(1, 1.0)], false, HOLD, start));
        for step in 1..3 {
            let mut events = vec![motion(1 + step, 1.0)];
            assert!(!hold.admit(&mut events, false, HOLD, start + step * 1_000_000));
            assert!(events.is_empty());
        }
        assert!(!hold.due(HOLD, start + HOLD - 1));
        assert_eq!(hold.remaining_ns(HOLD, start + 2_000_000), Some(1_000_000));
        assert!(hold.due(HOLD, start + HOLD));
        let mut events = Vec::new();
        hold.release_due(&mut events, start + HOLD);
        assert_eq!(events, vec![motion(2, 1.0), motion(3, 1.0)]);
        assert!(hold.is_empty());
        assert_eq!(hold.remaining_ns(HOLD, start + HOLD), None);
        // The next interval starts at the release, not at the first motion.
        assert!(!hold.admit(&mut vec![motion(4, 1.0)], false, HOLD, start + HOLD + 1));
    }

    #[test]
    fn a_button_releases_held_motion_ahead_of_itself() {
        let mut hold = MotionHold::new();
        assert!(hold.admit(&mut vec![motion(1, 1.0)], false, HOLD, 10));
        assert!(!hold.admit(&mut vec![motion(2, 2.0)], false, HOLD, 20));
        let mut events = vec![BUTTON];
        assert!(hold.admit(&mut events, false, HOLD, 30));
        assert_eq!(events, vec![motion(2, 2.0), BUTTON]);
        assert!(hold.is_empty());
    }

    #[test]
    fn continuations_and_a_lifted_hold_are_never_delayed() {
        let mut hold = MotionHold::new();
        assert!(hold.admit(&mut vec![motion(1, 1.0)], false, HOLD, 10));
        assert!(hold.admit(&mut vec![motion(2, 1.0)], true, HOLD, 20));
        assert!(!hold.admit(&mut vec![motion(3, 1.0)], false, HOLD, 30));
        // The reactor lifted the hold: a pointer lock or a pressed button.
        assert!(hold.due(0, 31));
        assert!(hold.admit(&mut vec![motion(4, 1.0)], false, 0, 32));
        assert!(hold.is_empty());
        hold.clear();
        assert!(hold.admit(&mut vec![motion(5, 1.0)], false, HOLD, 33));
    }

    #[test]
    fn held_motion_is_bounded() {
        let mut hold = MotionHold::new();
        assert!(hold.admit(&mut vec![motion(0, 1.0)], false, u64::MAX, 1));
        let released = (0..NATIVE_INPUT_DRAIN_BUDGET as u64)
            .any(|step| hold.admit(&mut vec![motion(step, 1.0)], false, u64::MAX, 2));
        assert!(released);
    }

    #[test]
    fn policy_names_round_trip_and_off_never_holds() {
        for batching in [
            PointerMotionBatching::Off,
            PointerMotionBatching::Half,
            PointerMotionBatching::Frame,
        ] {
            assert_eq!(
                PointerMotionBatching::parse(batching.as_str()),
                Some(batching)
            );
        }
        assert_eq!(PointerMotionBatching::parse("on"), None);
        assert_eq!(PointerMotionBatching::Off.hold_ns(6_060_606), 0);
        assert_eq!(PointerMotionBatching::Half.hold_ns(6_060_606), 3_030_303);
        assert_eq!(PointerMotionBatching::Frame.hold_ns(6_060_606), 6_060_606);
    }
}
