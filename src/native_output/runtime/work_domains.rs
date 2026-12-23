use super::{NativeWakeup, NativeWorkClass, NativeWorkDecision};
use oblivion_one::native::event_loop::NativeContinuationReason;

/// Runtime state that is not encoded in a single reactor wakeup.
///
/// This is deliberately a compact, allocation-free snapshot.  The native
/// loop uses it to keep readiness domains independent: input can be drained
/// without promoting a hardware cursor wake into a scene render, while an
/// explicit-sync or pacing deadline still gets serviced promptly.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeRuntimeState {
    pub(super) scene_dirty: bool,
    pub(super) visual_scene_debt: bool,
    pub(super) callback_only_frame_work_pending: bool,
    pub(super) visual_work_deadline_due: bool,
    pub(super) cursor_only_due: bool,
    pub(super) screen_capture_pending: bool,
    pub(super) explicit_sync_service_due: bool,
    pub(super) astrea_publication_due: bool,
    pub(super) commit_timing_planning_due: bool,
    pub(super) pacing_active: bool,
    pub(super) pacing_due: bool,
    pub(super) xwayland_generation_changed: bool,
    pub(super) xwayland_backend_commands_pending: bool,
    pub(super) recovery_required: bool,
    pub(super) shutdown_requested: bool,
    pub(super) input_backlog_pending: bool,
    pub(super) keyboard_repeat_due: bool,
    pub(super) hot_corner_due: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeWorkDomains {
    pub(super) input: bool,
    hardware_input: bool,
    keyboard_repeat: bool,
    hot_corner: bool,
    pub(super) controller: bool,
    pub(super) wayland_protocol: bool,
    pub(super) astrea_publication: bool,
    pub(super) commit_timing_planning: bool,
    pub(super) wayland_dispatch: bool,
    pub(super) scene: bool,
    pub(super) cursor: bool,
    pub(super) screen_capture: bool,
    pub(super) presentation: bool,
    pub(super) explicit_sync: bool,
    pub(super) surface_pacing: bool,
    pub(super) xwayland: bool,
    pub(super) control: bool,
    pub(super) system_action_transport: bool,
    pub(super) children: bool,
    pub(super) session: bool,
    pub(super) shutdown: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeCycleOperationPlan {
    pub(super) service_input: bool,
    pub(super) service_hardware_input: bool,
    pub(super) service_keyboard_repeat: bool,
    pub(super) service_hot_corner: bool,
    pub(super) service_controller: bool,
    pub(super) dispatch_wayland_read_side: bool,
    pub(super) service_screen_capture: bool,
    pub(super) service_acquire_and_prepare: bool,
    pub(super) explicit_sync_service: bool,
    pub(super) presentation_due: bool,
    pub(super) visual_scene_debt: bool,
}

impl NativeCycleOperationPlan {
    pub(super) const fn requires_presentation(
        redraw_requested: bool,
        frame_completed: bool,
        visual_work_created: bool,
    ) -> bool {
        redraw_requested || frame_completed || visual_work_created
    }

    pub(super) const fn presentation_admitted(
        self,
        redraw_requested: bool,
        frame_completed: bool,
        visual_work_created: bool,
    ) -> bool {
        self.presentation_due
            || self.visual_scene_debt
            || Self::requires_presentation(redraw_requested, frame_completed, visual_work_created)
    }

    pub(super) fn service_screen_capture_if_pending<E>(
        self,
        capture_pending: bool,
        service: impl FnOnce() -> Result<(), E>,
    ) -> Result<bool, E> {
        if !self.service_screen_capture || !capture_pending {
            return Ok(false);
        }
        service()?;
        Ok(true)
    }
}

/// Restrict the fast path to a single synchronization domain. Any other
/// readiness or continuation may carry independent presentation demand.
pub(super) fn isolated_primary_sync_wake(wakeup: &NativeWakeup) -> bool {
    let reasons = wakeup.reasons;
    reasons.bits().count_ones() == 1
        && (reasons.kms_commit_worker() || reasons.output_render_fence())
        && wakeup.continuation.is_empty()
}

/// Refresh ownership of the primary the kernel already holds, as the sync
/// fast path sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingPrimaryRefresh {
    Variable {
        policy_enabled: bool,
        request_confirmed: bool,
    },
    Fixed {
        ordinary_vsync: bool,
        /// A plan already ran with this target as its predecessor, so the
        /// once-per-target overlap evidence is recorded.
        overlap_observed: bool,
        direct_recovery_pending: bool,
    },
    /// Still waiting to be bound to a refresh.
    Deferred,
}

impl PendingPrimaryRefresh {
    pub(super) const fn planning_settled(self) -> bool {
        match self {
            Self::Variable {
                policy_enabled,
                request_confirmed,
            } => policy_enabled && request_confirmed,
            Self::Fixed {
                ordinary_vsync,
                overlap_observed,
                direct_recovery_pending,
            } => ordinary_vsync && overlap_observed && !direct_recovery_pending,
            Self::Deferred => false,
        }
    }
}

impl NativeRuntimeState {
    pub(super) fn blocks_primary_sync_fast_path(self) -> bool {
        self.scene_dirty
            || self.visual_scene_debt
            || self.callback_only_frame_work_pending
            || self.visual_work_deadline_due
            || self.cursor_only_due
            || self.screen_capture_pending
            || self.explicit_sync_service_due
            || self.astrea_publication_due
            || self.commit_timing_planning_due
            || self.pacing_due
            || self.xwayland_generation_changed
            || self.xwayland_backend_commands_pending
            || self.recovery_required
            || self.shutdown_requested
            || self.input_backlog_pending
            || self.keyboard_repeat_due
            || self.hot_corner_due
    }
}

impl NativeWorkDomains {
    pub(super) const fn diagnostic_bits(self) -> u32 {
        let mut bits = 0;
        if self.input {
            bits |= 1 << 0;
        }
        if self.wayland_protocol {
            bits |= 1 << 1;
        }
        if self.astrea_publication {
            bits |= 1 << 2;
        }
        if self.commit_timing_planning {
            bits |= 1 << 3;
        }
        if self.wayland_dispatch {
            bits |= 1 << 4;
        }
        if self.scene {
            bits |= 1 << 5;
        }
        if self.cursor {
            bits |= 1 << 6;
        }
        if self.screen_capture {
            bits |= 1 << 15;
        }
        if self.presentation {
            bits |= 1 << 7;
        }
        if self.explicit_sync {
            bits |= 1 << 8;
        }
        if self.surface_pacing {
            bits |= 1 << 9;
        }
        if self.xwayland {
            bits |= 1 << 10;
        }
        if self.control {
            bits |= 1 << 11;
        }
        if self.children {
            bits |= 1 << 12;
        }
        if self.session {
            bits |= 1 << 13;
        }
        if self.shutdown {
            bits |= 1 << 14;
        }
        if self.controller {
            bits |= 1 << 16;
        }
        if self.system_action_transport {
            bits |= 1 << 17;
        }
        bits
    }

    pub(super) const fn only_controller_work(self) -> bool {
        self.controller
            && !self.input
            && !self.wayland_protocol
            && !self.astrea_publication
            && !self.commit_timing_planning
            && !self.wayland_dispatch
            && !self.scene
            && !self.cursor
            && !self.screen_capture
            && !self.presentation
            && !self.explicit_sync
            && !self.surface_pacing
            && !self.xwayland
            && !self.control
            && !self.system_action_transport
            && !self.children
            && !self.session
            && !self.shutdown
    }

    pub(super) const fn only_system_action_transport_work(self) -> bool {
        self.system_action_transport
            && !self.input
            && !self.wayland_protocol
            && !self.astrea_publication
            && !self.commit_timing_planning
            && !self.wayland_dispatch
            && !self.scene
            && !self.cursor
            && !self.screen_capture
            && !self.presentation
            && !self.explicit_sync
            && !self.surface_pacing
            && !self.xwayland
            && !self.control
            && !self.controller
            && !self.children
            && !self.session
            && !self.shutdown
    }

    pub(super) const fn should_service_surface_pacing(self) -> bool {
        self.surface_pacing && !self.wayland_dispatch
    }

    pub(super) fn service_surface_pacing_if_due<E>(
        self,
        service: impl FnOnce() -> Result<bool, E>,
    ) -> Result<bool, E> {
        if !self.should_service_surface_pacing() {
            return Ok(false);
        }
        service()
    }

    pub(super) const fn should_service_surface_pacing_after_wayland(
        self,
        pacing_readiness_changed: bool,
    ) -> bool {
        self.surface_pacing || pacing_readiness_changed
    }

    pub(super) const fn operation_plan(self) -> NativeCycleOperationPlan {
        NativeCycleOperationPlan {
            service_input: self.input,
            service_hardware_input: self.hardware_input,
            service_keyboard_repeat: self.keyboard_repeat,
            service_hot_corner: self.hot_corner,
            service_controller: self.controller,
            dispatch_wayland_read_side: self.wayland_dispatch,
            service_screen_capture: self.screen_capture,
            service_acquire_and_prepare: self.scene || self.explicit_sync || self.screen_capture,
            explicit_sync_service: self.explicit_sync,
            presentation_due: self.presentation,
            visual_scene_debt: self.presentation && self.scene,
        }
    }

    pub(super) fn from_wakeup(
        wakeup: &NativeWakeup,
        state: &NativeRuntimeState,
    ) -> NativeWorkDecision {
        Self::classify(wakeup, state).decision()
    }

    pub(super) fn classify(wakeup: &NativeWakeup, state: &NativeRuntimeState) -> Self {
        let reasons = wakeup.reasons;
        let hardware_input = reasons.input()
            || state.input_backlog_pending
            || wakeup
                .continuation
                .contains(NativeContinuationReason::InputBacklog);
        let keyboard_repeat = state.keyboard_repeat_due;
        let hot_corner = state.hot_corner_due;
        let input = hardware_input || keyboard_repeat || hot_corner;
        let controller = reasons.controller()
            || wakeup
                .continuation
                .contains(NativeContinuationReason::ControllerBacklog);
        let wayland_protocol = reasons.wayland_listener() || reasons.wayland_clients();
        let control = reasons.control()
            || wakeup
                .continuation
                .contains(NativeContinuationReason::ControlTimeout);
        let system_action_transport =
            reasons.system_action_transport() || !wakeup.system_action_events.is_empty();
        let children = reasons.child_signal();
        let session = reasons.seat() || reasons.drm_hotplug();
        let xwayland = reasons.xwayland_listen()
            || reasons.xwayland_display_ready()
            || reasons.xwayland_xwm()
            || reasons.xwayland_stderr()
            || !wakeup.xwayland_events.is_empty()
            || wakeup
                .continuation
                .contains(NativeContinuationReason::XwaylandContinuation)
            || state.xwayland_generation_changed
            || state.xwayland_backend_commands_pending;
        let explicit_sync = reasons.explicit_sync_acquire()
            || !wakeup.explicit_sync_acquire_tokens.is_empty()
            || state.explicit_sync_service_due;
        let astrea_publication = state.astrea_publication_due
            || wakeup
                .continuation
                .contains(NativeContinuationReason::AstreaPublication);
        let commit_timing_planning = state.commit_timing_planning_due
            || wakeup
                .continuation
                .contains(NativeContinuationReason::CommitTimingPlanning);
        let cursor = reasons.cursor_io_worker()
            || reasons.keyboard_persistence_worker()
            || !wakeup.cursor_io_events.is_empty()
            || !wakeup.keyboard_persistence_events.is_empty()
            || state.cursor_only_due;
        let screen_capture = state.screen_capture_pending;
        let wayland_dispatch = wayland_protocol;
        let surface_pacing = state.pacing_due;
        let scene = state.scene_dirty
            || state.visual_scene_debt
            || state.visual_work_deadline_due
            || state.recovery_required;
        let presentation = reasons.drm()
            || reasons.kms_commit_worker()
            || reasons.render_worker()
            || reasons.output_render_fence()
            || wakeup
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
            || state.callback_only_frame_work_pending
            || state.visual_work_deadline_due
            || state.visual_scene_debt
            || state.cursor_only_due
            || state.recovery_required;

        Self {
            input,
            hardware_input,
            keyboard_repeat,
            hot_corner,
            controller,
            wayland_protocol,
            astrea_publication,
            commit_timing_planning,
            wayland_dispatch,
            scene,
            cursor,
            screen_capture,
            presentation,
            explicit_sync,
            surface_pacing,
            xwayland,
            control,
            system_action_transport,
            children,
            session,
            shutdown: state.shutdown_requested,
        }
    }

    pub(super) const fn decision(self) -> NativeWorkDecision {
        let protocol_work = self.wayland_protocol
            || self.astrea_publication
            || self.commit_timing_planning
            || self.xwayland
            || self.explicit_sync
            || self.screen_capture
            || self.surface_pacing
            || self.control
            || self.children
            || self.session;
        NativeWorkDecision::new(
            NativeWorkClass::from_flags(protocol_work, self.cursor, self.scene),
            self.xwayland,
            self.surface_pacing,
            self.explicit_sync,
            self.astrea_publication,
            self.commit_timing_planning,
            self.scene,
            self.control,
            self.children,
            self.session,
            self.shutdown,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oblivion_one::native::event_loop::{NativeContinuationReasons, WakeReasons};

    const INPUT: u32 = 1 << 3;
    const TIMER: u32 = 1 << 4;
    const WAYLAND_CLIENTS: u32 = 1 << 2;
    const EXPLICIT_SYNC_ACQUIRE: u32 = 1 << 5;
    const CHILD_SIGNAL: u32 = 1 << 6;
    const SEAT: u32 = 1 << 7;
    const XWAYLAND_XWM: u32 = 1 << 11;
    const KMS_COMMIT_WORKER: u32 = 1 << 13;
    const CONTROL: u32 = 1 << 14;
    const DMABUF_GPU_RELEASE: u32 = 1 << 16;
    const CONTROLLER: u32 = 1 << 20;
    const SYSTEM_ACTION: u32 = 1 << 21;
    const RENDER_WORKER: u32 = 1 << 22;

    fn wakeup(bits: u32) -> NativeWakeup {
        NativeWakeup {
            reasons: WakeReasons::from_bits(bits),
            continuation: NativeContinuationReasons::default(),
            ready_sources: 1,
            blocked_ns: 0,
            timer_lateness_ns: None,
            explicit_sync_acquire_tokens: Vec::new(),
            dmabuf_gpu_release_tokens: Vec::new(),
            xwayland_events: Vec::new(),
            control_events: Vec::new(),
            system_action_events: Default::default(),
            cursor_io_events: Vec::new(),
            keyboard_persistence_events: Vec::new(),
            controller_monitor_ready: false,
            controller_device_events: Vec::new(),
        }
    }

    fn state() -> NativeRuntimeState {
        NativeRuntimeState {
            pacing_active: false,
            ..NativeRuntimeState::default()
        }
    }

    #[test]
    fn input_with_stable_hardware_cursor_is_a_pure_input_fast_path() {
        let decision = NativeWorkDomains::from_wakeup(&wakeup(INPUT), &state());

        assert_eq!(decision.work_class, NativeWorkClass::NoOutputWork);
        assert!(!decision.service_primary_scene);
        assert!(!decision.service_xwayland);
        assert!(!decision.service_pacing);
    }

    #[test]
    fn input_only_readiness_does_not_request_wayland_read_dispatch() {
        let domains = NativeWorkDomains::classify(&wakeup(INPUT), &state());

        assert!(!domains.wayland_dispatch);
    }

    #[test]
    fn keyboard_repeat_is_input_work_without_hardware_or_output_work() {
        let repeat_state = NativeRuntimeState {
            keyboard_repeat_due: true,
            ..state()
        };
        let domains = NativeWorkDomains::classify(&wakeup(0), &repeat_state);
        let plan = domains.operation_plan();

        assert!(domains.input);
        assert_eq!(domains.decision().work_class, NativeWorkClass::NoOutputWork);
        assert!(plan.service_input);
        assert!(!plan.service_hardware_input);
        assert!(plan.service_keyboard_repeat);
        assert!(!plan.dispatch_wayland_read_side);
        assert!(!plan.service_acquire_and_prepare);
        assert!(!plan.presentation_due);
        assert!(!domains.wayland_dispatch);
        assert!(!domains.scene);
        assert!(!domains.cursor);
        assert!(!domains.presentation);
        assert!(!domains.explicit_sync);
    }

    #[test]
    fn hot_corner_deadline_is_input_work_without_a_hardware_event() {
        let runtime = NativeRuntimeState {
            hot_corner_due: true,
            ..state()
        };
        let plan = NativeWorkDomains::classify(&wakeup(0), &runtime).operation_plan();
        assert!(plan.service_input);
        assert!(plan.service_hot_corner);
        assert!(!plan.service_hardware_input);
        assert!(!plan.service_keyboard_repeat);
        assert!(!plan.dispatch_wayland_read_side);
    }

    #[test]
    fn system_action_transport_isolated_from_wayland_and_visual_work() {
        let domains = NativeWorkDomains::classify(&wakeup(SYSTEM_ACTION), &state());
        assert!(domains.system_action_transport);
        assert!(domains.only_system_action_transport_work());
        assert!(!domains.wayland_dispatch);
        assert!(!domains.scene);
        assert!(!domains.cursor);
        assert!(!domains.presentation);
        assert_eq!(domains.diagnostic_bits() & (1 << 17), 1 << 17);
    }

    #[test]
    fn child_signal_wakeup_bypasses_controller_and_transport_fast_paths() {
        let domains = NativeWorkDomains::classify(&wakeup(CHILD_SIGNAL), &state());

        assert!(domains.children);
        assert!(!domains.only_controller_work());
        assert!(!domains.only_system_action_transport_work());
    }

    #[test]
    fn system_action_handshake_deadline_timer_is_transport_only_work() {
        let mut wakeup = wakeup(TIMER);
        wakeup.reasons.mark_system_action_transport();
        let domains = NativeWorkDomains::classify(&wakeup, &state());

        assert!(domains.system_action_transport);
        assert!(domains.only_system_action_transport_work());
    }

    #[test]
    fn hardware_and_due_repeat_share_input_service_with_hardware_enabled() {
        let repeat_state = NativeRuntimeState {
            keyboard_repeat_due: true,
            ..state()
        };
        let plan = NativeWorkDomains::classify(&wakeup(INPUT), &repeat_state).operation_plan();

        assert!(plan.service_input);
        assert!(plan.service_hardware_input);
        assert!(plan.service_keyboard_repeat);
    }

    #[test]
    fn controller_only_readiness_is_a_separate_work_domain() {
        const CONTROLLER_DOMAIN: u32 = 1 << 16;

        let domains = NativeWorkDomains::classify(&wakeup(CONTROLLER), &state());
        let plan = domains.operation_plan();

        assert_eq!(domains.diagnostic_bits(), CONTROLLER_DOMAIN);
        assert!(domains.only_controller_work());
        assert!(plan.service_controller);
        assert!(!plan.service_input);
        assert!(!plan.dispatch_wayland_read_side);
        assert!(!plan.service_screen_capture);
        assert!(!plan.service_acquire_and_prepare);
        assert!(!plan.presentation_due);
        assert!(!plan.visual_scene_debt);
        assert!(!domains.scene);
        assert!(!domains.cursor);
        assert!(!domains.presentation);
    }

    #[test]
    fn controller_backlog_continuation_is_controller_only() {
        let mut wake = wakeup(0);
        wake.continuation = NativeContinuationReasons::default()
            .insert(NativeContinuationReason::ControllerBacklog);

        let domains = NativeWorkDomains::classify(&wake, &state());
        let plan = domains.operation_plan();

        assert!(domains.only_controller_work());
        assert!(plan.service_controller);
        assert!(!plan.service_input);
        assert!(!plan.dispatch_wayland_read_side);
        assert!(!plan.presentation_due);
    }

    #[test]
    fn pending_input_backlog_is_serviceable_without_new_fd_readiness() {
        let mut state = state();
        state.input_backlog_pending = true;

        let domains = NativeWorkDomains::classify(&wakeup(0), &state);

        assert!(domains.input);
        assert!(domains.operation_plan().service_input);
        assert!(!domains.wayland_dispatch);
    }

    #[test]
    fn isolated_sync_wake_excludes_mixed_and_continuation_events() {
        assert!(isolated_primary_sync_wake(&wakeup(KMS_COMMIT_WORKER)));
        assert!(isolated_primary_sync_wake(&wakeup(1 << 8)));
        for bits in [
            0,
            INPUT,
            TIMER,
            RENDER_WORKER,
            KMS_COMMIT_WORKER | WAYLAND_CLIENTS,
            KMS_COMMIT_WORKER | (1 << 8),
            (1 << 8) | INPUT,
            (1 << 8) | 1,
        ] {
            assert!(!isolated_primary_sync_wake(&wakeup(bits)));
        }
        let mut event = wakeup(KMS_COMMIT_WORKER);
        event.continuation = event
            .continuation
            .insert(NativeContinuationReason::FrameScheduler);
        assert!(!isolated_primary_sync_wake(&event));
    }

    #[test]
    fn fixed_primary_skips_planning_only_after_its_target_was_observed() {
        let fixed = |ordinary_vsync, overlap_observed, direct_recovery_pending| {
            PendingPrimaryRefresh::Fixed {
                ordinary_vsync,
                overlap_observed,
                direct_recovery_pending,
            }
            .planning_settled()
        };
        assert!(fixed(true, true, false));
        assert!(!fixed(true, false, false));
        assert!(!fixed(false, true, false));
        assert!(!fixed(true, true, true));

        let variable = |policy_enabled, request_confirmed| {
            PendingPrimaryRefresh::Variable {
                policy_enabled,
                request_confirmed,
            }
            .planning_settled()
        };
        assert!(variable(true, true));
        assert!(!variable(false, true));
        assert!(!variable(true, false));
        assert!(!PendingPrimaryRefresh::Deferred.planning_settled());
    }

    #[test]
    fn sync_fast_path_never_ignores_independent_runtime_demand() {
        assert!(!state().blocks_primary_sync_fast_path());
        macro_rules! blocked {
            ($($field:ident),+ $(,)?) => {$(
                assert!(NativeRuntimeState { $field: true, ..state() }
                    .blocks_primary_sync_fast_path(), stringify!($field));
            )+}
        }
        blocked!(
            scene_dirty,
            visual_scene_debt,
            callback_only_frame_work_pending,
            visual_work_deadline_due,
            cursor_only_due,
            screen_capture_pending,
            explicit_sync_service_due,
            astrea_publication_due,
            commit_timing_planning_due,
            pacing_due,
            xwayland_generation_changed,
            xwayland_backend_commands_pending,
            recovery_required,
            shutdown_requested,
            input_backlog_pending,
            keyboard_repeat_due,
            hot_corner_due
        );
    }

    #[test]
    fn dmabuf_gpu_release_readiness_does_not_schedule_output_work() {
        let domains = NativeWorkDomains::classify(&wakeup(DMABUF_GPU_RELEASE), &state());

        assert!(!domains.scene);
        assert!(!domains.wayland_dispatch);
        assert!(!domains.presentation);
        assert!(!domains.cursor);
    }

    #[test]
    fn prepare_decisions_are_independent_of_late_runtime_queries() {
        let prepare = |wake: &NativeWakeup, state: &NativeRuntimeState| {
            let plan = NativeWorkDomains::classify(wake, state).operation_plan();
            (
                plan.service_acquire_and_prepare,
                plan.explicit_sync_service,
                plan.service_screen_capture,
            )
        };
        for bits in 0..64 {
            let early = NativeRuntimeState {
                scene_dirty: bits & 1 != 0,
                visual_scene_debt: bits & 2 != 0,
                visual_work_deadline_due: bits & 4 != 0,
                screen_capture_pending: bits & 8 != 0,
                explicit_sync_service_due: bits & 16 != 0,
                recovery_required: bits & 32 != 0,
                ..Default::default()
            };
            let full = NativeRuntimeState {
                callback_only_frame_work_pending: true,
                cursor_only_due: true,
                astrea_publication_due: true,
                commit_timing_planning_due: true,
                pacing_active: true,
                pacing_due: true,
                xwayland_generation_changed: true,
                xwayland_backend_commands_pending: true,
                shutdown_requested: true,
                input_backlog_pending: true,
                keyboard_repeat_due: true,
                hot_corner_due: true,
                ..early
            };
            for reason in [INPUT, TIMER, EXPLICIT_SYNC_ACQUIRE, KMS_COMMIT_WORKER] {
                let wake = wakeup(reason);
                assert_eq!(prepare(&wake, &early), prepare(&wake, &full));
            }
        }
    }

    #[test]
    fn explicit_presentation_demand_always_wins_over_reclassification() {
        for bits in 0..32 {
            let plan = NativeCycleOperationPlan {
                presentation_due: bits & 8 != 0,
                visual_scene_debt: bits & 16 != 0,
                ..Default::default()
            };
            let redraw = bits & 1 != 0;
            let completed = bits & 2 != 0;
            let visual = bits & 4 != 0;
            let required =
                NativeCycleOperationPlan::requires_presentation(redraw, completed, visual);
            assert_eq!(required, bits & 7 != 0);
            assert_eq!(
                required || plan.presentation_admitted(false, false, false),
                plan.presentation_admitted(redraw, completed, visual)
            );
        }
    }

    #[test]
    fn callback_only_frame_work_admits_presentation_after_wayland_dispatch() {
        let wayland_wakeup = wakeup(WAYLAND_CLIENTS);
        let before_dispatch = state();
        let before_domains = NativeWorkDomains::classify(&wayland_wakeup, &before_dispatch);

        assert!(before_domains.wayland_dispatch);
        assert!(!before_domains.presentation);
        assert!(!before_domains.scene);

        let after_dispatch = NativeRuntimeState {
            callback_only_frame_work_pending: true,
            ..before_dispatch
        };
        let domains = NativeWorkDomains::classify(&wayland_wakeup, &after_dispatch);
        let plan = domains.operation_plan();

        assert!(domains.presentation);
        assert!(!domains.scene);
        assert!(plan.presentation_due);
        assert!(plan.presentation_admitted(false, false, false));
        assert!(!plan.visual_scene_debt);
        assert!(!plan.service_acquire_and_prepare);
    }

    #[test]
    fn frame_scheduler_continuation_is_presentation_only() {
        let mut wake = wakeup(0);
        wake.continuation =
            NativeContinuationReasons::default().insert(NativeContinuationReason::FrameScheduler);

        let domains = NativeWorkDomains::classify(&wake, &state());
        let plan = domains.operation_plan();

        assert!(domains.presentation);
        assert!(!domains.scene);
        assert!(plan.presentation_due);
        assert!(!plan.visual_scene_debt);
        assert!(!plan.service_acquire_and_prepare);
    }

    #[test]
    fn kms_worker_submission_wakeup_reenters_presentation_without_polling() {
        let domains = NativeWorkDomains::classify(&wakeup(KMS_COMMIT_WORKER), &state());
        let plan = domains.operation_plan();
        assert!(domains.presentation);
        assert!(plan.presentation_admitted(false, false, false));
        assert!(!domains.scene);
        assert!(!plan.service_acquire_and_prepare);
    }

    #[test]
    fn render_worker_completion_wakeup_reenters_presentation_planning() {
        let domains = NativeWorkDomains::classify(&wakeup(RENDER_WORKER), &state());
        let plan = domains.operation_plan();

        assert!(domains.presentation);
        assert!(plan.presentation_due);
        assert!(!domains.scene);
        assert!(!plan.service_acquire_and_prepare);
    }

    #[test]
    fn combined_input_and_wayland_readiness_keeps_both_domains_once() {
        let domains = NativeWorkDomains::classify(&wakeup(INPUT | WAYLAND_CLIENTS), &state());

        assert!(domains.input);
        assert!(domains.wayland_dispatch);
        assert!(!domains.should_service_surface_pacing());
    }

    #[test]
    fn one_thousand_independent_input_wakes_do_not_count_as_wayland_ticks() {
        let mut input_cycles = 0;
        let mut wayland_read_dispatches = 0;

        for _ in 0..1_000 {
            let operation_plan =
                NativeWorkDomains::classify(&wakeup(INPUT), &state()).operation_plan();
            input_cycles += u64::from(operation_plan.service_input);
            wayland_read_dispatches += u64::from(operation_plan.dispatch_wayland_read_side);
        }

        assert_eq!(input_cycles, 1_000);
        assert_eq!(wayland_read_dispatches, 0);
    }

    #[test]
    fn one_thousand_independent_input_cycles_use_production_service_gates() {
        // This is the native cycle's stable-state service plan: a future
        // Commit Timing transaction is intentionally represented by no due
        // domain because its deadline/candidate service is not ready.
        let stable_future_transaction = state();
        let mut input_services = 0;
        let mut wayland_read_dispatches = 0;
        let mut explicit_sync_services = 0;
        let mut acquire_prepare_services = 0;
        let mut pacing_services = 0;
        let mut presentation_plans = 0;
        let mut commit_timing_plans = 0;

        for _ in 0..1_000 {
            let domains = NativeWorkDomains::classify(&wakeup(INPUT), &stable_future_transaction);
            let plan = domains.operation_plan();
            input_services += u64::from(plan.service_input);
            wayland_read_dispatches += u64::from(plan.dispatch_wayland_read_side);
            explicit_sync_services += u64::from(plan.explicit_sync_service);
            acquire_prepare_services += u64::from(plan.service_acquire_and_prepare);
            pacing_services += u64::from(domains.should_service_surface_pacing());
            presentation_plans += u64::from(plan.presentation_admitted(false, false, false));
            commit_timing_plans += u64::from(domains.commit_timing_planning);
        }

        assert_eq!(input_services, 1_000);
        assert_eq!(wayland_read_dispatches, 0);
        assert_eq!(explicit_sync_services, 0);
        assert_eq!(acquire_prepare_services, 0);
        assert_eq!(pacing_services, 0);
        assert_eq!(presentation_plans, 0);
        assert_eq!(commit_timing_plans, 0);
    }

    #[test]
    fn explicit_sync_notifier_readiness_is_serviceable_without_pending_state_scan() {
        let plan =
            NativeWorkDomains::classify(&wakeup(EXPLICIT_SYNC_ACQUIRE), &state()).operation_plan();

        assert!(plan.explicit_sync_service);
        assert!(plan.service_acquire_and_prepare);
    }

    #[test]
    fn input_with_explicit_sync_requires_acquire_service() {
        let decision =
            NativeWorkDomains::from_wakeup(&wakeup(INPUT | EXPLICIT_SYNC_ACQUIRE), &state());

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_explicit_sync_acquire);
    }

    #[test]
    fn acquire_service_without_output_work_does_not_admit_presentation() {
        let plan = NativeWorkDomains::classify(
            &wakeup(EXPLICIT_SYNC_ACQUIRE),
            &NativeRuntimeState {
                explicit_sync_service_due: true,
                ..state()
            },
        )
        .operation_plan();

        assert!(plan.service_acquire_and_prepare);
        assert!(!plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn pending_capture_requires_acquire_prepare_but_not_presentation() {
        let domains = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        );
        let plan = domains.operation_plan();

        assert!(domains.screen_capture);
        assert!(plan.service_screen_capture);
        assert!(plan.service_acquire_and_prepare);
        assert!(!plan.presentation_due);
        assert!(!plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn running_active_session_services_capture_without_a_redraw() {
        use super::super::{
            cycle::screen_capture_delivery_is_allowed, session::NativeSessionState,
            shutdown::NativeShutdownLifecycle,
        };

        let shutdown = NativeShutdownLifecycle::new();
        let session = NativeSessionState::Active;
        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let mut serviced = false;

        assert!(screen_capture_delivery_is_allowed(
            shutdown.is_running(),
            session.permits_output(),
        ));
        assert!(
            plan.service_screen_capture_if_pending(true, || {
                serviced = true;
                Ok::<_, ()>(())
            })
            .unwrap()
        );
        assert!(serviced);
        assert!(!plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn suspended_session_terminalizes_capture_without_delivering_pixels() {
        use super::super::{
            cycle::screen_capture_delivery_is_allowed, session::NativeSessionState,
            shutdown::NativeShutdownLifecycle,
        };

        let shutdown = NativeShutdownLifecycle::new();
        let session = NativeSessionState::Suspended;
        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let mut pending_request = Some(());
        let mut service_calls = 0;
        let mut failures = 0;

        if !screen_capture_delivery_is_allowed(shutdown.is_running(), session.permits_output()) {
            pending_request.take();
            failures += 1;
        } else {
            plan.service_screen_capture_if_pending(pending_request.is_some(), || {
                service_calls += 1;
                Ok::<_, ()>(())
            })
            .unwrap();
        }

        assert_eq!(failures, 1);
        assert_eq!(service_calls, 0);
        assert!(pending_request.is_none());
    }

    #[test]
    fn pending_capture_is_protocol_only_work() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(!decision.service_primary_scene);
    }

    #[test]
    fn capture_and_presentation_stages_run_after_a_bounded_launch_batch() {
        use super::super::{
            cycle::process_launch_backlog_needs_immediate_continuation,
            shutdown::NativeShutdownLifecycle,
        };

        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                visual_scene_debt: true,
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let process_launch_backlog_remains = true;
        let shutdown_running = NativeShutdownLifecycle::new().is_running();
        let mut stages = Vec::new();

        if process_launch_backlog_needs_immediate_continuation(
            process_launch_backlog_remains,
            shutdown_running,
        ) {
            stages.push("process_launch_continuation");
        }
        if plan.service_acquire_and_prepare {
            stages.push("acquire_prepare");
        }
        let capture_serviced = plan
            .service_screen_capture_if_pending(true, || {
                stages.push("screen_capture");
                Ok::<_, ()>(())
            })
            .unwrap();
        if plan.presentation_admitted(false, false, false) {
            stages.push("presentation");
        }

        assert!(capture_serviced);
        assert_eq!(
            stages,
            [
                "process_launch_continuation",
                "acquire_prepare",
                "screen_capture",
                "presentation"
            ]
        );
    }

    #[test]
    fn capture_only_cycle_reaches_capture_service_without_presentation() {
        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let mut capture_services = 0;

        let capture_serviced = plan
            .service_screen_capture_if_pending(true, || {
                capture_services += 1;
                Ok::<_, ()>(())
            })
            .unwrap();

        assert!(capture_serviced);
        assert_eq!(capture_services, 1);
        assert!(!plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn worker_busy_capture_stays_queued_until_completion() {
        use super::super::cycle::{
            screen_capture_backlog_needs_immediate_continuation,
            screen_capture_waits_for_render_worker,
        };

        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let mut pending_request = Some(());
        let worker_active = true;
        let mut worker_busy = true;
        let mut capture_service_calls = 0;

        plan.service_screen_capture_if_pending(pending_request.is_some(), || {
            capture_service_calls += 1;
            if !screen_capture_waits_for_render_worker(worker_active, worker_busy) {
                pending_request.take();
            }
            Ok::<_, ()>(())
        })
        .unwrap();
        assert!(pending_request.is_some());
        assert!(!screen_capture_backlog_needs_immediate_continuation(
            pending_request.is_some(),
            worker_active,
            worker_busy,
        ));

        worker_busy = false;
        plan.service_screen_capture_if_pending(pending_request.is_some(), || {
            capture_service_calls += 1;
            if !screen_capture_waits_for_render_worker(worker_active, worker_busy) {
                pending_request.take();
            }
            Ok::<_, ()>(())
        })
        .unwrap();

        assert_eq!(capture_service_calls, 2);
        assert!(pending_request.is_none());
    }

    #[test]
    fn repeated_capture_backlog_services_one_request_per_turn() {
        use super::super::cycle::screen_capture_backlog_needs_immediate_continuation;

        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                screen_capture_pending: true,
                ..state()
            },
        )
        .operation_plan();
        let mut pending_requests = 128usize;
        let mut services = 0;
        let mut continuations = 0;

        while pending_requests > 0 {
            assert!(
                plan.service_screen_capture_if_pending(true, || {
                    pending_requests -= 1;
                    services += 1;
                    Ok::<_, ()>(())
                })
                .unwrap()
            );
            continuations += usize::from(screen_capture_backlog_needs_immediate_continuation(
                pending_requests > 0,
                false,
                false,
            ));
        }

        assert_eq!(services, 128);
        assert_eq!(continuations, 127);
        assert_eq!(pending_requests, 0);
    }

    #[test]
    fn active_scene_debt_admits_presentation_without_a_redraw_edge() {
        let domains = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                visual_scene_debt: true,
                ..state()
            },
        );
        let plan = domains.operation_plan();

        assert!(domains.scene);
        assert!(domains.presentation);
        assert!(plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn async_scene_publication_is_reclassified_at_the_presentation_boundary() {
        let initial = NativeWorkDomains::classify(&wakeup(0), &state()).operation_plan();
        assert!(!initial.presentation_admitted(false, false, false));

        // An acquire/fifo completion can publish after the first classification
        // and without leaving a redraw edge or frame-prepare callback behind.
        let after_publication = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                visual_scene_debt: true,
                ..state()
            },
        )
        .operation_plan();
        assert!(after_publication.service_acquire_and_prepare);
        assert!(after_publication.presentation_admitted(false, false, false));
    }

    #[test]
    fn coalesced_scene_generations_need_one_level_service_until_acknowledged() {
        let mut last_rendered = 41;
        let mut current = last_rendered;
        for next in [42, 43, 44] {
            assert!(super::super::commit_timing::logical_scene_changed(
                last_rendered,
                next,
            ));
            // The acknowledgement remains at the last sampled scene while
            // newer publications coalesce behind the same level-triggered
            // debt.
            current = next;
        }
        let plan = NativeWorkDomains::classify(
            &wakeup(0),
            &NativeRuntimeState {
                visual_scene_debt: true,
                ..state()
            },
        )
        .operation_plan();
        assert!(plan.presentation_admitted(false, false, false));
        last_rendered = current;
        assert!(!super::super::commit_timing::logical_scene_changed(
            last_rendered,
            current
        ));
    }

    #[test]
    fn acknowledged_scene_debt_returns_to_true_idle() {
        let plan = NativeWorkDomains::classify(&wakeup(0), &state()).operation_plan();

        assert!(!plan.visual_scene_debt);
        assert!(!plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn cursor_only_output_does_not_admit_acquire_service() {
        let plan = NativeWorkDomains::classify(
            &wakeup(TIMER),
            &NativeRuntimeState {
                cursor_only_due: true,
                ..state()
            },
        )
        .operation_plan();

        assert!(!plan.service_acquire_and_prepare);
        assert!(plan.presentation_admitted(false, false, false));
    }

    #[test]
    fn pending_ordered_transaction_does_not_masquerade_as_explicit_sync_service() {
        let domains = NativeWorkDomains::classify(
            &wakeup(INPUT),
            &NativeRuntimeState {
                scene_dirty: true,
                ..state()
            },
        );

        assert!(!domains.explicit_sync);
    }

    #[test]
    fn input_with_pacing_deadline_requires_pacing_service() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(INPUT | TIMER),
            &NativeRuntimeState {
                pacing_due: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_pacing);
    }

    #[test]
    fn astrea_publication_deadline_is_protocol_only() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(TIMER),
            &NativeRuntimeState {
                astrea_publication_due: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_astrea_publication);
        assert!(!decision.service_primary_scene);
    }

    #[test]
    fn commit_timing_planning_is_protocol_only_and_independent_of_scene_work() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(INPUT),
            &NativeRuntimeState {
                commit_timing_planning_due: true,
                scene_dirty: false,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_commit_timing_planning);
        assert!(!decision.service_primary_scene);
    }

    #[test]
    fn one_thousand_future_pacing_input_cycles_do_not_service_pacing() {
        let mut pacing_services = 0;
        let state = NativeRuntimeState {
            pacing_active: true,
            pacing_due: false,
            ..state()
        };
        for _ in 0..1_000 {
            let domains = NativeWorkDomains::classify(&wakeup(INPUT), &state);
            domains
                .service_surface_pacing_if_due(|| {
                    pacing_services += 1;
                    Ok::<bool, ()>(false)
                })
                .unwrap();
        }

        assert_eq!(pacing_services, 0);
    }

    #[test]
    fn due_pacing_service_returns_the_visual_handoff() {
        let domains = NativeWorkDomains::classify(
            &wakeup(TIMER),
            &NativeRuntimeState {
                pacing_due: true,
                ..state()
            },
        );

        assert!(
            domains
                .service_surface_pacing_if_due(|| Ok::<bool, ()>(true))
                .unwrap()
        );
    }

    #[test]
    fn active_future_pacing_does_not_promote_an_unrelated_timer() {
        let domains = NativeWorkDomains::classify(
            &wakeup(TIMER),
            &NativeRuntimeState {
                pacing_active: true,
                pacing_due: false,
                ..state()
            },
        );

        assert!(!domains.surface_pacing);
    }

    #[test]
    fn wayland_dispatch_services_only_new_pacing_readiness() {
        let domains = NativeWorkDomains::classify(
            &wakeup(WAYLAND_CLIENTS),
            &NativeRuntimeState {
                pacing_active: true,
                pacing_due: false,
                ..state()
            },
        );

        assert!(!domains.should_service_surface_pacing_after_wayland(false));
        assert!(domains.should_service_surface_pacing_after_wayland(true));
    }

    #[test]
    fn input_does_not_service_an_older_commit_timing_plan() {
        let domains = NativeWorkDomains::classify(
            &wakeup(INPUT),
            &NativeRuntimeState {
                commit_timing_planning_due: false,
                ..state()
            },
        );

        assert!(!domains.commit_timing_planning);
    }

    #[test]
    fn input_with_xwm_readiness_requires_xwayland_service() {
        let decision = NativeWorkDomains::from_wakeup(&wakeup(INPUT | XWAYLAND_XWM), &state());

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_xwayland);
    }

    #[test]
    fn pending_xwayland_backend_commands_require_xwayland_service() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(0),
            &NativeRuntimeState {
                xwayland_backend_commands_pending: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::ProtocolOnly);
        assert!(decision.service_xwayland);
    }

    #[test]
    fn input_with_control_child_and_session_readiness_services_each_domain() {
        let domains =
            NativeWorkDomains::classify(&wakeup(INPUT | CONTROL | CHILD_SIGNAL | SEAT), &state());

        assert!(!domains.wayland_dispatch);
        assert!(domains.control);
        assert!(domains.children);
        assert!(domains.session);
        assert_eq!(domains.decision().work_class, NativeWorkClass::ProtocolOnly);
    }

    #[test]
    fn input_with_cursor_deadline_is_cursor_only() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(INPUT),
            &NativeRuntimeState {
                cursor_only_due: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::CursorOnly);
        assert!(!decision.service_primary_scene);
    }

    #[test]
    fn timer_only_cursor_planning_wake_enters_presentation_without_scene_work() {
        let wakeup = wakeup(TIMER);
        let state = NativeRuntimeState {
            cursor_only_due: true,
            ..state()
        };
        let domains = NativeWorkDomains::classify(&wakeup, &state);
        let operation_plan = domains.operation_plan();

        assert!(domains.cursor);
        assert!(domains.presentation);
        assert!(!domains.scene);
        assert!(!domains.wayland_dispatch);
        assert!(operation_plan.presentation_admitted(false, false, false));
        assert!(!operation_plan.service_acquire_and_prepare);
    }

    #[test]
    fn timer_only_sync_cursor_admission_enters_presentation_without_scene_work() {
        let wakeup = wakeup(TIMER);
        let state = NativeRuntimeState {
            // Freshness remains overdue while the synchronous transport waits
            // for the replacement target's physical admission point.
            cursor_only_due: true,
            ..state()
        };
        let domains = NativeWorkDomains::classify(&wakeup, &state);
        let operation_plan = domains.operation_plan();

        assert!(domains.cursor);
        assert!(domains.presentation);
        assert!(!domains.scene);
        assert!(!domains.wayland_dispatch);
        assert!(operation_plan.presentation_admitted(false, false, false));
        assert!(!operation_plan.service_acquire_and_prepare);
    }

    #[test]
    fn input_with_scene_dirty_or_interaction_is_primary_scene() {
        let decision = NativeWorkDomains::from_wakeup(
            &wakeup(INPUT),
            &NativeRuntimeState {
                scene_dirty: true,
                ..state()
            },
        );

        assert_eq!(decision.work_class, NativeWorkClass::PrimaryScene);
        assert!(decision.service_primary_scene);
    }

    #[test]
    fn queued_visual_work_waits_until_its_deadline() {
        let waiting = NativeWorkDomains::from_wakeup(
            &wakeup(INPUT),
            &NativeRuntimeState {
                visual_work_deadline_due: false,
                ..state()
            },
        );
        assert_eq!(waiting.work_class, NativeWorkClass::NoOutputWork);
        assert!(!waiting.service_primary_scene);

        let due = NativeWorkDomains::from_wakeup(
            &wakeup(TIMER),
            &NativeRuntimeState {
                visual_work_deadline_due: true,
                ..state()
            },
        );
        assert_eq!(due.work_class, NativeWorkClass::PrimaryScene);
        assert!(due.service_primary_scene);
    }
}
