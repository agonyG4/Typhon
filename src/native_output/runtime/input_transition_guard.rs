use crate::native_output::input::NativeInputRoutingTransition;

pub const MAX_INPUT_ROUTING_GUARD_CHECKPOINTS: u8 = 6;

/// Input microturns one cycle may spend on standing checkpoints.
///
/// The input worker parks once its queue holds `CHUNK_CAPACITY` (4) chunks and
/// stops dispatching libinput until the reactor consumes one, which at a 1 kHz
/// pointer is only a few milliseconds of unconsumed input. Servicing at most
/// that many chunks mid-cycle is enough to keep the producer running through a
/// long tail without letting input starve the tail's own work.
pub const MAX_STANDING_INPUT_CHECKPOINTS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NativeInputRoutingGuardCheckpoint {
    AfterTransition = 0,
    BeforeSurfacePacing = 1,
    BeforeCursorAndControl = 2,
    BeforeXwaylandScene = 3,
    BeforeAcquirePrepare = 4,
    BeforePresentation = 5,
    /// Standing checkpoints only: the armed guard's budget of six is already
    /// spent by the points above, so it never visits this one.
    BeforeCaptureBacklog = 6,
}

impl NativeInputRoutingGuardCheckpoint {
    pub(super) const fn index(self) -> u8 {
        self as u8
    }

    /// Whether a cycle without a routing transition polls here. The first two
    /// points directly follow the cycle's own input dispatch, so there is
    /// nothing new to find; the rest sit in front of work that can run long.
    pub(super) const fn polls_without_transition(self) -> bool {
        !matches!(self, Self::AfterTransition | Self::BeforeSurfacePacing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeRoutingGuardDecision {
    NoBarrier,
    ContinueCycleTail,
    ServiceFreshInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardState {
    Disarmed,
    Armed {
        transition: NativeInputRoutingTransition,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeInputTransitionLatencyGuard {
    state: GuardState,
    checkpoints_used: u8,
    standing_used: u8,
}

impl Default for NativeInputTransitionLatencyGuard {
    fn default() -> Self {
        Self {
            state: GuardState::Disarmed,
            checkpoints_used: 0,
            standing_used: 0,
        }
    }
}

impl NativeInputTransitionLatencyGuard {
    pub(super) fn arm(&mut self, transition: NativeInputRoutingTransition) {
        self.state = GuardState::Armed { transition };
        self.checkpoints_used = 0;
    }

    pub(super) const fn armed(&self) -> bool {
        matches!(self.state, GuardState::Armed { .. })
    }

    #[cfg(test)]
    pub(super) const fn checkpoints_used(&self) -> u8 {
        self.checkpoints_used
    }

    pub(super) fn checkpoint(
        &mut self,
        _checkpoint: NativeInputRoutingGuardCheckpoint,
        input_serviceable: bool,
    ) -> NativeRoutingGuardDecision {
        let GuardState::Armed { transition } = self.state else {
            return NativeRoutingGuardDecision::NoBarrier;
        };

        if self.checkpoints_used >= MAX_INPUT_ROUTING_GUARD_CHECKPOINTS {
            self.state = GuardState::Disarmed;
            return NativeRoutingGuardDecision::ContinueCycleTail;
        }

        self.checkpoints_used = self.checkpoints_used.saturating_add(1);
        if input_serviceable {
            self.state = GuardState::Disarmed;
            NativeRoutingGuardDecision::ServiceFreshInput
        } else if self.checkpoints_used >= MAX_INPUT_ROUTING_GUARD_CHECKPOINTS {
            self.state = GuardState::Disarmed;
            NativeRoutingGuardDecision::ContinueCycleTail
        } else {
            self.state = GuardState::Armed { transition };
            NativeRoutingGuardDecision::ContinueCycleTail
        }
    }

    #[cfg(test)]
    pub(super) const fn standing_used(&self) -> u8 {
        self.standing_used
    }

    /// Checkpoint for a cycle that no routing transition armed. It only ever
    /// asks the readiness probe, a non-blocking look at the input queue, and
    /// never decides anything else: the armed guard keeps its own budget and
    /// semantics, so this does nothing while that guard is armed.
    ///
    /// Not-ready costs nothing against the budget; only a serviced microturn
    /// does, and an exhausted budget stops probing altogether.
    pub(super) fn standing_checkpoint_with_readiness<E>(
        &mut self,
        checkpoint: NativeInputRoutingGuardCheckpoint,
        readiness: impl FnOnce() -> Result<bool, E>,
    ) -> Result<NativeRoutingGuardDecision, E> {
        if self.armed()
            || !checkpoint.polls_without_transition()
            || self.standing_used >= MAX_STANDING_INPUT_CHECKPOINTS
        {
            return Ok(NativeRoutingGuardDecision::NoBarrier);
        }
        if readiness()? {
            self.standing_used = self.standing_used.saturating_add(1);
            Ok(NativeRoutingGuardDecision::ServiceFreshInput)
        } else {
            Ok(NativeRoutingGuardDecision::ContinueCycleTail)
        }
    }

    pub(super) fn checkpoint_with_readiness<E>(
        &mut self,
        checkpoint: NativeInputRoutingGuardCheckpoint,
        readiness: impl FnOnce() -> Result<bool, E>,
    ) -> Result<NativeRoutingGuardDecision, E> {
        if !self.armed() {
            return Ok(NativeRoutingGuardDecision::NoBarrier);
        }
        if self.checkpoints_used >= MAX_INPUT_ROUTING_GUARD_CHECKPOINTS {
            return Ok(self.checkpoint(checkpoint, false));
        }
        Ok(self.checkpoint(checkpoint, readiness()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::input::NativeInputRoutingTransition;
    use oblivion_one::compositor::PointerConstraintBackendId;

    fn transition() -> NativeInputRoutingTransition {
        NativeInputRoutingTransition::LockedActivated(PointerConstraintBackendId {
            constraint_id: 7,
            generation: 3,
        })
    }

    #[test]
    fn input_arriving_after_checkpoint_zero_preempts_before_next_tail_phase() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let mut order = Vec::new();
        guard.arm(transition());
        order.push("transition");

        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::AfterTransition,
                    || Ok::<bool, std::convert::Infallible>(false),
                )
                .unwrap(),
            NativeRoutingGuardDecision::ContinueCycleTail
        );
        order.push("checkpoint(false)");
        order.push("cheap_tail");
        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::BeforeSurfacePacing,
                    || Ok::<bool, std::convert::Infallible>(true),
                )
                .unwrap(),
            NativeRoutingGuardDecision::ServiceFreshInput
        );
        order.push("fresh_input");
        order.push("expensive_tail");

        assert_eq!(
            order,
            vec![
                "transition",
                "checkpoint(false)",
                "cheap_tail",
                "fresh_input",
                "expensive_tail"
            ]
        );
        assert_eq!(guard.checkpoints_used(), 2);
        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::BeforeCursorAndControl,
                    || Ok::<bool, std::convert::Infallible>(true),
                )
                .unwrap(),
            NativeRoutingGuardDecision::NoBarrier
        );
    }

    #[test]
    fn no_input_finishes_after_a_fixed_number_of_checkpoints() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        guard.arm(transition());

        for checkpoint in [
            NativeInputRoutingGuardCheckpoint::AfterTransition,
            NativeInputRoutingGuardCheckpoint::BeforeSurfacePacing,
            NativeInputRoutingGuardCheckpoint::BeforeCursorAndControl,
            NativeInputRoutingGuardCheckpoint::BeforeXwaylandScene,
            NativeInputRoutingGuardCheckpoint::BeforeAcquirePrepare,
            NativeInputRoutingGuardCheckpoint::BeforePresentation,
        ] {
            assert_eq!(
                guard
                    .checkpoint_with_readiness(checkpoint, || {
                        Ok::<bool, std::convert::Infallible>(false)
                    })
                    .unwrap(),
                NativeRoutingGuardDecision::ContinueCycleTail
            );
        }

        assert_eq!(
            guard.checkpoints_used(),
            MAX_INPUT_ROUTING_GUARD_CHECKPOINTS
        );
        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::BeforePresentation,
                    || Ok::<bool, std::convert::Infallible>(false),
                )
                .unwrap(),
            NativeRoutingGuardDecision::NoBarrier
        );
    }

    #[test]
    fn no_transition_has_no_guard_checkpoints() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probe_called = std::cell::Cell::new(false);

        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::AfterTransition,
                    || {
                        probe_called.set(true);
                        Ok::<bool, std::convert::Infallible>(true)
                    },
                )
                .unwrap(),
            NativeRoutingGuardDecision::NoBarrier
        );
        assert_eq!(guard.checkpoints_used(), 0);
        assert!(!probe_called.get());
    }

    fn standing(
        guard: &mut NativeInputTransitionLatencyGuard,
        checkpoint: NativeInputRoutingGuardCheckpoint,
        ready: bool,
        probes: &std::cell::Cell<u32>,
    ) -> NativeRoutingGuardDecision {
        guard
            .standing_checkpoint_with_readiness(checkpoint, || {
                probes.set(probes.get() + 1);
                Ok::<bool, std::convert::Infallible>(ready)
            })
            .unwrap()
    }

    #[test]
    fn standing_checkpoint_services_ready_input_without_a_transition() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probes = std::cell::Cell::new(0);

        assert_eq!(
            standing(
                &mut guard,
                NativeInputRoutingGuardCheckpoint::BeforeAcquirePrepare,
                true,
                &probes
            ),
            NativeRoutingGuardDecision::ServiceFreshInput
        );
        assert_eq!(guard.standing_used(), 1);
        // The standing path never arms the transition guard on its own.
        assert!(!guard.armed());
    }

    #[test]
    fn standing_checkpoint_with_nothing_waiting_is_free() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probes = std::cell::Cell::new(0);

        // Quiet checkpoints must not spend the budget, however many there are.
        for _ in 0..10 {
            assert_eq!(
                standing(
                    &mut guard,
                    NativeInputRoutingGuardCheckpoint::BeforePresentation,
                    false,
                    &probes
                ),
                NativeRoutingGuardDecision::ContinueCycleTail
            );
        }
        assert_eq!(guard.standing_used(), 0);
        assert_eq!(probes.get(), 10);
    }

    #[test]
    fn standing_budget_is_bounded_and_stops_probing_once_spent() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probes = std::cell::Cell::new(0);

        for _ in 0..MAX_STANDING_INPUT_CHECKPOINTS {
            assert_eq!(
                standing(
                    &mut guard,
                    NativeInputRoutingGuardCheckpoint::BeforeCaptureBacklog,
                    true,
                    &probes
                ),
                NativeRoutingGuardDecision::ServiceFreshInput
            );
        }
        let probes_when_spent = probes.get();
        // Continuous input cannot keep the tail from ever running.
        assert_eq!(
            standing(
                &mut guard,
                NativeInputRoutingGuardCheckpoint::BeforePresentation,
                true,
                &probes
            ),
            NativeRoutingGuardDecision::NoBarrier
        );
        assert_eq!(probes.get(), probes_when_spent);
        assert_eq!(guard.standing_used(), MAX_STANDING_INPUT_CHECKPOINTS);
    }

    #[test]
    fn standing_checkpoint_defers_to_the_armed_transition_guard() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probes = std::cell::Cell::new(0);
        guard.arm(transition());

        // The armed guard owns its own budget and semantics.
        assert_eq!(
            standing(
                &mut guard,
                NativeInputRoutingGuardCheckpoint::BeforeAcquirePrepare,
                true,
                &probes
            ),
            NativeRoutingGuardDecision::NoBarrier
        );
        assert_eq!(probes.get(), 0);
        assert_eq!(guard.checkpoints_used(), 0);
        assert_eq!(guard.standing_used(), 0);
    }

    #[test]
    fn standing_checkpoint_skips_points_that_directly_follow_dispatch() {
        let probes = std::cell::Cell::new(0);
        for checkpoint in [
            NativeInputRoutingGuardCheckpoint::AfterTransition,
            NativeInputRoutingGuardCheckpoint::BeforeSurfacePacing,
        ] {
            let mut guard = NativeInputTransitionLatencyGuard::default();
            assert_eq!(
                standing(&mut guard, checkpoint, true, &probes),
                NativeRoutingGuardDecision::NoBarrier
            );
        }
        assert_eq!(probes.get(), 0);

        for checkpoint in [
            NativeInputRoutingGuardCheckpoint::BeforeCursorAndControl,
            NativeInputRoutingGuardCheckpoint::BeforeXwaylandScene,
            NativeInputRoutingGuardCheckpoint::BeforeAcquirePrepare,
            NativeInputRoutingGuardCheckpoint::BeforePresentation,
            NativeInputRoutingGuardCheckpoint::BeforeCaptureBacklog,
        ] {
            let mut guard = NativeInputTransitionLatencyGuard::default();
            assert_eq!(
                standing(&mut guard, checkpoint, true, &probes),
                NativeRoutingGuardDecision::ServiceFreshInput,
                "{checkpoint:?}"
            );
        }
    }

    #[test]
    fn a_standing_service_does_not_spend_a_later_transitions_budget() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        let probes = std::cell::Cell::new(0);
        assert_eq!(
            standing(
                &mut guard,
                NativeInputRoutingGuardCheckpoint::BeforeXwaylandScene,
                true,
                &probes
            ),
            NativeRoutingGuardDecision::ServiceFreshInput
        );

        // A transition found by that microturn gets its full six checkpoints.
        guard.arm(transition());
        assert_eq!(guard.checkpoints_used(), 0);
        assert!(guard.armed());
    }

    #[test]
    fn replacing_a_transition_restarts_its_bounded_guard_budget() {
        let mut guard = NativeInputTransitionLatencyGuard::default();
        guard.arm(transition());
        assert_eq!(
            guard
                .checkpoint_with_readiness(
                    NativeInputRoutingGuardCheckpoint::AfterTransition,
                    || Ok::<bool, std::convert::Infallible>(false),
                )
                .unwrap(),
            NativeRoutingGuardDecision::ContinueCycleTail
        );

        guard.arm(NativeInputRoutingTransition::ConfinedActivated(
            PointerConstraintBackendId {
                constraint_id: 8,
                generation: 4,
            },
        ));
        assert_eq!(guard.checkpoints_used(), 0);
        assert!(guard.armed());
    }
}
