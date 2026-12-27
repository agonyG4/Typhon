use crate::native_output::kms_worker::KmsCommitWorkerTransport;
use oblivion_one::native::event_loop::NativeEventLoop;
pub(crate) use oblivion_one::native::event_loop::{
    NativeContinuationReason, NativeContinuationReasons,
};
use oblivion_one::native::scheduler::{
    SchedulerDecision, SchedulerWakeDeadline, SchedulerWakeDeadlineKind,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NativePageflipTimeoutOwner {
    #[default]
    MainThread,
    KmsWorker,
}

impl From<KmsCommitWorkerTransport> for NativePageflipTimeoutOwner {
    fn from(transport: KmsCommitWorkerTransport) -> Self {
        match transport {
            KmsCommitWorkerTransport::Synchronous => Self::MainThread,
            KmsCommitWorkerTransport::Worker => Self::KmsWorker,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeDeadlineOwner {
    FrameScheduler,
    PresentationTarget,
    AtomicCommitWatchdog,
    ExplicitSyncFallback,
    XwaylandTimeout,
    CursorResponse,
    CursorPlanningRetry,
    CursorSynchronousAdmission,
    ControlTimeout,
    SystemActionTransport,
    SurfacePacing,
    DmabufRetry,
    OutputConfiguration,
    KeyboardRepeat,
    ScratchMaintenance,
    CursorAnimation,
    SecondaryHold,
    ResizeConfigureLead,
    IdleNotification,
    HotCorner,
    Wallpaper,
    SecurityRestart,
    VrrOverlap,
    NightShift,
}

const DEADLINE_OWNER_COUNT: usize = 24;

const fn deadline_owner_index(owner: NativeDeadlineOwner) -> usize {
    match owner {
        NativeDeadlineOwner::FrameScheduler => 0,
        NativeDeadlineOwner::PresentationTarget => 1,
        NativeDeadlineOwner::AtomicCommitWatchdog => 2,
        NativeDeadlineOwner::ExplicitSyncFallback => 3,
        NativeDeadlineOwner::XwaylandTimeout => 4,
        NativeDeadlineOwner::CursorResponse => 5,
        NativeDeadlineOwner::ControlTimeout => 6,
        NativeDeadlineOwner::SurfacePacing => 7,
        NativeDeadlineOwner::DmabufRetry => 8,
        NativeDeadlineOwner::OutputConfiguration => 9,
        NativeDeadlineOwner::KeyboardRepeat => 10,
        NativeDeadlineOwner::SystemActionTransport => 11,
        NativeDeadlineOwner::CursorPlanningRetry => 12,
        NativeDeadlineOwner::CursorSynchronousAdmission => 13,
        NativeDeadlineOwner::ScratchMaintenance => 14,
        NativeDeadlineOwner::CursorAnimation => 15,
        NativeDeadlineOwner::SecondaryHold => 16,
        NativeDeadlineOwner::ResizeConfigureLead => 17,
        NativeDeadlineOwner::IdleNotification => 18,
        NativeDeadlineOwner::HotCorner => 19,
        NativeDeadlineOwner::Wallpaper => 20,
        NativeDeadlineOwner::SecurityRestart => 21,
        NativeDeadlineOwner::VrrOverlap => 22,
        NativeDeadlineOwner::NightShift => 23,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeDeadline {
    pub(crate) owner: NativeDeadlineOwner,
    pub(crate) at_ns: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NativeSchedulerWakeRequirement {
    #[default]
    None,
    Deadline(NativeDeadline),
    ImmediatePresentation {
        action: SchedulerDecision,
    },
}

impl NativeSchedulerWakeRequirement {
    pub(crate) const fn deadline(self) -> Option<NativeDeadline> {
        match self {
            Self::Deadline(deadline) => Some(deadline),
            Self::None | Self::ImmediatePresentation { .. } => None,
        }
    }

    pub(crate) const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeWakePlan {
    pub(crate) continuation: NativeContinuationReasons,
    pub(crate) deadline: Option<NativeDeadline>,
}

impl NativeWakePlan {
    /// Combines two heads' plans: every continuation reason, earliest deadline.
    pub(crate) fn merge(self, other: Self) -> Self {
        let deadline = match (self.deadline, other.deadline) {
            (Some(left), Some(right)) => Some(if right.at_ns < left.at_ns {
                right
            } else {
                left
            }),
            (left, right) => left.or(right),
        };
        Self {
            continuation: self.continuation.union(other.continuation),
            deadline,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct NativeWakePlanInputs {
    pub(crate) now_ns: u64,
    pub(crate) scheduler_wake_requirement: NativeSchedulerWakeRequirement,
    pub(crate) primary_deadline: Option<NativeDeadline>,
    pub(crate) atomic_commit_watchdog_deadline_ns: Option<u64>,
    pub(crate) explicit_sync_fallback_deadline_ns: Option<u64>,
    pub(crate) xwayland_timeout_deadline_ns: Option<u64>,
    pub(crate) cursor_response_deadline_ns: Option<u64>,
    pub(crate) cursor_planning_deadline_ns: Option<u64>,
    pub(crate) cursor_sync_admission_deadline_ns: Option<u64>,
    pub(crate) control_timeout_deadline_ns: Option<u64>,
    pub(crate) system_action_transport_deadline_ns: Option<u64>,
    pub(crate) surface_pacing_deadline_ns: Option<u64>,
    pub(crate) dmabuf_retry_deadline_ns: Option<u64>,
    pub(crate) output_configuration_deadline_ns: Option<u64>,
    pub(crate) keyboard_repeat_deadline_ns: Option<u64>,
    pub(crate) hot_corner_deadline_ns: Option<u64>,
    pub(crate) scratch_maintenance_deadline_ns: Option<u64>,
    pub(crate) cursor_animation_deadline_ns: Option<u64>,
    pub(crate) wallpaper_deadline_ns: Option<u64>,
    /// A secondary-only repaint held for the fullscreen cadence owner.
    pub(crate) secondary_hold_deadline_ns: Option<u64>,
    pub(crate) vrr_overlap_deadline_ns: Option<u64>,
    pub(crate) night_shift_deadline_ns: Option<u64>,
    /// When the pending interactive resize configure has to go out, or when
    /// a client that owes a resize frame counts as stalled.
    pub(crate) resize_configure_lead_deadline_ns: Option<u64>,
    /// Earliest ext-idle-notify timer.
    pub(crate) idle_notification_deadline_ns: Option<u64>,
    pub(crate) input_backlog: bool,
    pub(crate) astrea_publication: bool,
    pub(crate) commit_timing_planning: bool,
    pub(crate) xwayland_continuation: bool,
    pub(crate) control_timeout_pending: bool,
    pub(crate) scene_visual_debt_continuation: bool,
}

#[derive(Debug, Default)]
pub(crate) struct NativeWakeAuthorityMetrics {
    pub(crate) runtime_timer_arms: u64,
    pub(crate) runtime_timer_disarms: u64,
    pub(crate) runtime_timer_unchanged_plans: u64,
    pub(crate) stale_deadline_rearms: u64,
    pub(crate) past_deadline_arms: u64,
    pub(crate) stale_deadline_arms_by_owner: [u64; DEADLINE_OWNER_COUNT],
    pub(crate) past_deadline_arms_by_owner: [u64; DEADLINE_OWNER_COUNT],
    pub(crate) input_backlog_continuations: u64,
    pub(crate) astrea_publication_continuations: u64,
    pub(crate) commit_timing_planning_continuations: u64,
    pub(crate) xwayland_continuations: u64,
    pub(crate) control_timeout_continuations: u64,
    pub(crate) scene_visual_debt_continuations: u64,
    pub(crate) frame_scheduler_continuations: u64,
    pub(crate) scene_visual_debt_without_wake_owner: u64,
    pub(crate) deadline_owner_frame_scheduler: u64,
    pub(crate) deadline_owner_presentation_target: u64,
    pub(crate) deadline_owner_atomic_watchdog: u64,
    pub(crate) deadline_owner_explicit_sync: u64,
    pub(crate) deadline_owner_xwayland: u64,
    pub(crate) deadline_owner_cursor: u64,
    pub(crate) deadline_owner_cursor_planning_retry: u64,
    pub(crate) deadline_owner_cursor_sync_admission: u64,
    pub(crate) deadline_owner_control: u64,
    pub(crate) deadline_owner_surface_pacing: u64,
    pub(crate) deadline_owner_dmabuf_retry: u64,
    pub(crate) deadline_owner_output_configuration: u64,
    pub(crate) deadline_owner_keyboard_repeat: u64,
    pub(crate) deadline_owner_scratch_maintenance: u64,
}

impl NativeWakeAuthorityMetrics {
    pub(crate) fn note_continuation(&mut self, reason: NativeContinuationReason) {
        match reason {
            NativeContinuationReason::InputBacklog => {
                self.input_backlog_continuations =
                    self.input_backlog_continuations.saturating_add(1)
            }
            NativeContinuationReason::AstreaPublication => {
                self.astrea_publication_continuations =
                    self.astrea_publication_continuations.saturating_add(1)
            }
            NativeContinuationReason::CommitTimingPlanning => {
                self.commit_timing_planning_continuations =
                    self.commit_timing_planning_continuations.saturating_add(1)
            }
            NativeContinuationReason::XwaylandContinuation => {
                self.xwayland_continuations = self.xwayland_continuations.saturating_add(1)
            }
            NativeContinuationReason::ControlTimeout => {
                self.control_timeout_continuations =
                    self.control_timeout_continuations.saturating_add(1)
            }
            NativeContinuationReason::SceneVisualDebt => {
                self.scene_visual_debt_continuations =
                    self.scene_visual_debt_continuations.saturating_add(1)
            }
            NativeContinuationReason::FrameScheduler => {
                self.frame_scheduler_continuations =
                    self.frame_scheduler_continuations.saturating_add(1)
            }
            NativeContinuationReason::ControllerBacklog
            | NativeContinuationReason::ProcessLaunchBacklog
            | NativeContinuationReason::ScreenCaptureBacklog => {}
        }
    }

    pub(crate) fn note_scene_visual_debt_without_wake_owner(&mut self) {
        self.scene_visual_debt_without_wake_owner =
            self.scene_visual_debt_without_wake_owner.saturating_add(1);
    }

    pub(crate) fn observe_plan(
        &mut self,
        plan: NativeWakePlan,
        now_ns: u64,
        previously_armed: Option<u64>,
        fired_deadline_ns: Option<u64>,
    ) {
        if plan.deadline.map(|deadline| deadline.at_ns.max(1)) == previously_armed {
            self.runtime_timer_unchanged_plans =
                self.runtime_timer_unchanged_plans.saturating_add(1);
            return;
        }
        match plan.deadline {
            Some(deadline) => {
                self.runtime_timer_arms = self.runtime_timer_arms.saturating_add(1);
                if deadline.at_ns <= now_ns {
                    self.past_deadline_arms = self.past_deadline_arms.saturating_add(1);
                    let owner = deadline_owner_index(deadline.owner);
                    self.past_deadline_arms_by_owner[owner] =
                        self.past_deadline_arms_by_owner[owner].saturating_add(1);
                }
                if fired_deadline_ns.is_some_and(|previous| previous == deadline.at_ns)
                    && deadline.at_ns <= now_ns
                {
                    self.stale_deadline_rearms = self.stale_deadline_rearms.saturating_add(1);
                    let owner = deadline_owner_index(deadline.owner);
                    self.stale_deadline_arms_by_owner[owner] =
                        self.stale_deadline_arms_by_owner[owner].saturating_add(1);
                }
                match deadline.owner {
                    NativeDeadlineOwner::FrameScheduler => {
                        self.deadline_owner_frame_scheduler =
                            self.deadline_owner_frame_scheduler.saturating_add(1)
                    }
                    NativeDeadlineOwner::PresentationTarget => {
                        self.deadline_owner_presentation_target =
                            self.deadline_owner_presentation_target.saturating_add(1)
                    }
                    NativeDeadlineOwner::AtomicCommitWatchdog => {
                        self.deadline_owner_atomic_watchdog =
                            self.deadline_owner_atomic_watchdog.saturating_add(1)
                    }
                    NativeDeadlineOwner::ExplicitSyncFallback => {
                        self.deadline_owner_explicit_sync =
                            self.deadline_owner_explicit_sync.saturating_add(1)
                    }
                    NativeDeadlineOwner::XwaylandTimeout => {
                        self.deadline_owner_xwayland =
                            self.deadline_owner_xwayland.saturating_add(1)
                    }
                    NativeDeadlineOwner::CursorResponse => {
                        self.deadline_owner_cursor = self.deadline_owner_cursor.saturating_add(1)
                    }
                    NativeDeadlineOwner::CursorPlanningRetry => {
                        self.deadline_owner_cursor_planning_retry =
                            self.deadline_owner_cursor_planning_retry.saturating_add(1)
                    }
                    NativeDeadlineOwner::CursorSynchronousAdmission => {
                        self.deadline_owner_cursor_sync_admission =
                            self.deadline_owner_cursor_sync_admission.saturating_add(1)
                    }
                    NativeDeadlineOwner::ControlTimeout => {
                        self.deadline_owner_control = self.deadline_owner_control.saturating_add(1)
                    }
                    NativeDeadlineOwner::SystemActionTransport
                    | NativeDeadlineOwner::CursorAnimation
                    | NativeDeadlineOwner::SecondaryHold
                    | NativeDeadlineOwner::ResizeConfigureLead
                    | NativeDeadlineOwner::IdleNotification
                    | NativeDeadlineOwner::HotCorner
                    | NativeDeadlineOwner::Wallpaper
                    | NativeDeadlineOwner::SecurityRestart
                    | NativeDeadlineOwner::VrrOverlap
                    | NativeDeadlineOwner::NightShift => {}
                    NativeDeadlineOwner::SurfacePacing => {
                        self.deadline_owner_surface_pacing =
                            self.deadline_owner_surface_pacing.saturating_add(1)
                    }
                    NativeDeadlineOwner::DmabufRetry => {
                        self.deadline_owner_dmabuf_retry =
                            self.deadline_owner_dmabuf_retry.saturating_add(1)
                    }
                    NativeDeadlineOwner::OutputConfiguration => {
                        self.deadline_owner_output_configuration =
                            self.deadline_owner_output_configuration.saturating_add(1)
                    }
                    NativeDeadlineOwner::KeyboardRepeat => {
                        self.deadline_owner_keyboard_repeat =
                            self.deadline_owner_keyboard_repeat.saturating_add(1)
                    }
                    NativeDeadlineOwner::ScratchMaintenance => {
                        self.deadline_owner_scratch_maintenance =
                            self.deadline_owner_scratch_maintenance.saturating_add(1)
                    }
                }
            }
            None => {
                self.runtime_timer_disarms = self.runtime_timer_disarms.saturating_add(1);
            }
        }
    }

    pub(crate) fn observe_plan_after_wake(
        &mut self,
        plan: NativeWakePlan,
        now_ns: u64,
        event_loop: &mut NativeEventLoop,
    ) {
        let fired_deadline_ns = event_loop.take_fired_deadline_ns();
        self.observe_plan(
            plan,
            now_ns,
            event_loop.armed_deadline_ns(),
            fired_deadline_ns,
        );
    }

    pub(crate) fn summary_line(&self, event_loop: &NativeEventLoop) -> String {
        format!(
            "event=native_wake_authority_summary runtime_timer_arms={} runtime_timer_disarms={} runtime_timer_unchanged_plans={} runtime_continuation_requests={} runtime_continuation_coalesced={} runtime_continuation_wakes={} input_backlog_continuations={} astrea_publication_continuations={} commit_timing_planning_continuations={} xwayland_continuations={} control_timeout_continuations={} scene_visual_debt_continuations={} frame_scheduler_continuations={} scene_visual_debt_without_wake_owner={} stale_deadline_rearms={} past_deadline_arms={} stale_frame_scheduler={} stale_presentation_target={} stale_atomic_watchdog={} stale_explicit_sync={} stale_xwayland={} stale_cursor={} stale_cursor_planning_retry={} stale_cursor_sync_admission={} stale_control={} stale_surface_pacing={} stale_dmabuf_retry={} stale_output_configuration={} stale_keyboard_repeat={} stale_scratch_maintenance={} past_frame_scheduler={} past_presentation_target={} past_atomic_watchdog={} past_explicit_sync={} past_xwayland={} past_cursor={} past_cursor_planning_retry={} past_cursor_sync_admission={} past_control={} past_surface_pacing={} past_dmabuf_retry={} past_output_configuration={} past_keyboard_repeat={} past_scratch_maintenance={} deadline_owner_frame_scheduler={} deadline_owner_presentation_target={} deadline_owner_atomic_watchdog={} deadline_owner_explicit_sync={} deadline_owner_xwayland={} deadline_owner_cursor={} deadline_owner_cursor_planning_retry={} deadline_owner_cursor_sync_admission={} deadline_owner_control={} deadline_owner_surface_pacing={} deadline_owner_dmabuf_retry={} deadline_owner_output_configuration={} deadline_owner_keyboard_repeat={} deadline_owner_scratch_maintenance={}",
            self.runtime_timer_arms,
            self.runtime_timer_disarms,
            self.runtime_timer_unchanged_plans,
            event_loop.continuation_requests(),
            event_loop.continuation_coalesced(),
            event_loop.continuation_wakes(),
            self.input_backlog_continuations,
            self.astrea_publication_continuations,
            self.commit_timing_planning_continuations,
            self.xwayland_continuations,
            self.control_timeout_continuations,
            self.scene_visual_debt_continuations,
            self.frame_scheduler_continuations,
            self.scene_visual_debt_without_wake_owner,
            self.stale_deadline_rearms,
            self.past_deadline_arms,
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::FrameScheduler)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::PresentationTarget)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::AtomicCommitWatchdog)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ExplicitSyncFallback)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::XwaylandTimeout)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorResponse)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorPlanningRetry)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorSynchronousAdmission)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ControlTimeout)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::SurfacePacing)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::DmabufRetry)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::OutputConfiguration)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::KeyboardRepeat)],
            self.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ScratchMaintenance)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::FrameScheduler)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::PresentationTarget)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::AtomicCommitWatchdog)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ExplicitSyncFallback)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::XwaylandTimeout)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorResponse)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorPlanningRetry)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorSynchronousAdmission)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ControlTimeout)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::SurfacePacing)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::DmabufRetry)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::OutputConfiguration)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::KeyboardRepeat)],
            self.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ScratchMaintenance)],
            self.deadline_owner_frame_scheduler,
            self.deadline_owner_presentation_target,
            self.deadline_owner_atomic_watchdog,
            self.deadline_owner_explicit_sync,
            self.deadline_owner_xwayland,
            self.deadline_owner_cursor,
            self.deadline_owner_cursor_planning_retry,
            self.deadline_owner_cursor_sync_admission,
            self.deadline_owner_control,
            self.deadline_owner_surface_pacing,
            self.deadline_owner_dmabuf_retry,
            self.deadline_owner_output_configuration,
            self.deadline_owner_keyboard_repeat,
            self.deadline_owner_scratch_maintenance,
        )
    }
}

pub(crate) fn build_native_wake_plan(inputs: NativeWakePlanInputs) -> NativeWakePlan {
    let mut continuation = NativeContinuationReasons::default();
    let mut deadline = inputs.scheduler_wake_requirement.deadline();
    deadline = earliest_deadline(deadline, inputs.night_shift_deadline_ns.map(|at_ns|
        NativeDeadline { owner: NativeDeadlineOwner::NightShift, at_ns }));
    deadline = earliest_deadline(deadline,inputs.vrr_overlap_deadline_ns.map(|at_ns| NativeDeadline { owner:NativeDeadlineOwner::VrrOverlap,at_ns }));

    deadline = earliest_deadline(
        deadline,
        inputs.wallpaper_deadline_ns.map(|at_ns| NativeDeadline {
            owner: NativeDeadlineOwner::Wallpaper,
            at_ns,
        }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .scratch_maintenance_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::ScratchMaintenance,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .cursor_animation_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::CursorAnimation,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .secondary_hold_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::SecondaryHold,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .resize_configure_lead_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::ResizeConfigureLead,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .idle_notification_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::IdleNotification,
                at_ns,
            }),
    );
    if matches!(
        inputs.scheduler_wake_requirement,
        NativeSchedulerWakeRequirement::ImmediatePresentation { .. }
    ) {
        continuation = continuation.insert(NativeContinuationReason::FrameScheduler);
    }
    if inputs.input_backlog {
        continuation = continuation.insert(NativeContinuationReason::InputBacklog);
    }
    if inputs.astrea_publication {
        continuation = continuation.insert(NativeContinuationReason::AstreaPublication);
    }
    if inputs.commit_timing_planning {
        continuation = continuation.insert(NativeContinuationReason::CommitTimingPlanning);
    }
    if inputs.xwayland_continuation {
        continuation = continuation.insert(NativeContinuationReason::XwaylandContinuation);
    }
    if inputs.control_timeout_pending {
        continuation = continuation.insert(NativeContinuationReason::ControlTimeout);
    }
    if inputs.scene_visual_debt_continuation {
        continuation = continuation.insert(NativeContinuationReason::SceneVisualDebt);
    }

    deadline = earliest_deadline(deadline, inputs.primary_deadline);
    deadline = earliest_deadline(
        deadline,
        inputs.hot_corner_deadline_ns.map(|at_ns| NativeDeadline {
            owner: NativeDeadlineOwner::HotCorner,
            at_ns,
        }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .atomic_commit_watchdog_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::AtomicCommitWatchdog,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .keyboard_repeat_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::KeyboardRepeat,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .explicit_sync_fallback_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::ExplicitSyncFallback,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .xwayland_timeout_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::XwaylandTimeout,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .cursor_response_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::CursorResponse,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .cursor_planning_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::CursorPlanningRetry,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .control_timeout_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::ControlTimeout,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .system_action_transport_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::SystemActionTransport,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .surface_pacing_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::SurfacePacing,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs.dmabuf_retry_deadline_ns.map(|at_ns| NativeDeadline {
            owner: NativeDeadlineOwner::DmabufRetry,
            at_ns,
        }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .cursor_sync_admission_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::CursorSynchronousAdmission,
                at_ns,
            }),
    );
    deadline = earliest_deadline(
        deadline,
        inputs
            .output_configuration_deadline_ns
            .map(|at_ns| NativeDeadline {
                owner: NativeDeadlineOwner::OutputConfiguration,
                at_ns,
            }),
    );

    let _ = inputs.now_ns;
    NativeWakePlan {
        continuation,
        deadline,
    }
}

pub(crate) const fn cycle_tail_requires_runtime_wake_plan(
    presentation_work: bool,
    input_backlog: bool,
    visual_scene_debt: bool,
    cursor_temporal_work: bool,
) -> bool {
    !presentation_work || input_backlog || visual_scene_debt || cursor_temporal_work
}

pub(crate) fn native_deadline_from_scheduler(deadline: SchedulerWakeDeadline) -> NativeDeadline {
    let owner = match deadline.kind {
        SchedulerWakeDeadlineKind::RenderStart | SchedulerWakeDeadlineKind::SubmitNotBefore => {
            NativeDeadlineOwner::PresentationTarget
        }
        SchedulerWakeDeadlineKind::ProtocolRefresh
        | SchedulerWakeDeadlineKind::PageFlipWatchdog => NativeDeadlineOwner::FrameScheduler,
    };
    NativeDeadline {
        owner,
        at_ns: deadline.at_ns,
    }
}

pub(crate) fn scheduler_deadline_for_timeout_owner(
    deadline: Option<SchedulerWakeDeadline>,
    owner: NativePageflipTimeoutOwner,
) -> Option<NativeDeadline> {
    deadline
        .filter(|deadline| {
            owner == NativePageflipTimeoutOwner::MainThread
                || deadline.kind != SchedulerWakeDeadlineKind::PageFlipWatchdog
        })
        .map(native_deadline_from_scheduler)
}

pub(crate) fn scheduler_wake_requirement_for_action(
    action: SchedulerDecision,
    deadline: Option<SchedulerWakeDeadline>,
    owner: NativePageflipTimeoutOwner,
) -> NativeSchedulerWakeRequirement {
    match action {
        SchedulerDecision::WaitForRefresh => scheduler_deadline_for_timeout_owner(deadline, owner)
            .map_or(
                NativeSchedulerWakeRequirement::None,
                NativeSchedulerWakeRequirement::Deadline,
            ),
        SchedulerDecision::WaitForBuffer | SchedulerDecision::WaitForPageFlip => {
            scheduler_deadline_for_timeout_owner(
                deadline.filter(|deadline| {
                    deadline.kind == SchedulerWakeDeadlineKind::PageFlipWatchdog
                }),
                owner,
            )
            .map_or(
                NativeSchedulerWakeRequirement::None,
                NativeSchedulerWakeRequirement::Deadline,
            )
        }
        SchedulerDecision::WaitForWorkerQueue | SchedulerDecision::Idle => {
            NativeSchedulerWakeRequirement::None
        }
        SchedulerDecision::Render
        | SchedulerDecision::RenderAhead
        | SchedulerDecision::SubmitReady
        | SchedulerDecision::SubmitReadyLate
        | SchedulerDecision::ReadyTargetInvalidated
        | SchedulerDecision::CompleteProtocolOnly
        | SchedulerDecision::PageFlipWatchdogExpired => {
            NativeSchedulerWakeRequirement::ImmediatePresentation { action }
        }
    }
}

pub(crate) fn atomic_commit_watchdog_deadline_for_timeout_owner(
    deadline_ns: Option<u64>,
    owner: NativePageflipTimeoutOwner,
) -> Option<u64> {
    (owner == NativePageflipTimeoutOwner::MainThread)
        .then_some(deadline_ns)
        .flatten()
}

const fn earliest_deadline(
    current: Option<NativeDeadline>,
    candidate: Option<NativeDeadline>,
) -> Option<NativeDeadline> {
    match (current, candidate) {
        (Some(current), Some(candidate)) if candidate.at_ns < current.at_ns => Some(candidate),
        (Some(current), Some(_)) => Some(current),
        (None, Some(candidate)) => Some(candidate),
        (current, None) => current,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_output::runtime::NativeCursorOutputArbitration;
    use oblivion_one::native::presentation_deadline::{
        MonotonicTimestampNs, PresentationTarget, PresentationTargetReason, PrimaryRefreshClaim,
    };
    use oblivion_one::native::scheduler::{
        NativeFrameScheduler, NativeOutputPacingMode, SchedulerCapabilities, SchedulerDecision,
        SchedulerFrameContext, apply_atomic_commit_lane_guard,
    };
    use std::time::Duration;

    fn ready_target(submit_not_before: u64) -> PresentationTarget {
        let presentation_time = submit_not_before.saturating_add(1_000_000);
        PresentationTarget {
            sequence: 1,
            presentation_time: MonotonicTimestampNs::new(presentation_time),
            submit_not_before: MonotonicTimestampNs::new(submit_not_before),
            render_start_deadline: MonotonicTimestampNs::new(submit_not_before),
            refresh_interval: Duration::from_nanos(6_060_606),
            reason: PresentationTargetReason::PredictedPressure,
            clock_generation: 1,
            estimated: false,
            predicted_unreachable: false,
            physical_claim: PrimaryRefreshClaim {
                sequence: 1,
                presentation_time: MonotonicTimestampNs::new(presentation_time),
                clock_generation: 1,
            },
            selection_evidence: Default::default(),
        }
    }

    fn ready_frame_observation(now_ns: u64) -> (SchedulerDecision, Option<SchedulerWakeDeadline>) {
        let target = ready_target(5_000_000);
        let mut scheduler = NativeFrameScheduler::new(165, 0);
        scheduler.note_ready_frame(Some(target));
        let action = scheduler.decision_with_context(SchedulerFrameContext {
            pacing_mode: NativeOutputPacingMode::PredictiveTriple,
            capabilities: SchedulerCapabilities::legacy(),
            presentation_target: Some(target),
            predicted_total_cost: Duration::ZERO,
            now: MonotonicTimestampNs::new(now_ns),
            render_target_available: true,
            render_ahead_allowed: false,
            ready_frame_present: true,
            ready_target_current: true,
            worker_queue_available: false,
        });
        let wake_deadline =
            matches!(action, SchedulerDecision::WaitForRefresh).then_some(SchedulerWakeDeadline {
                kind: SchedulerWakeDeadlineKind::SubmitNotBefore,
                at_ns: target.submit_not_before().get(),
            });
        (action, wake_deadline)
    }

    fn cursor_wake_plan(
        arbitration: &NativeCursorOutputArbitration,
        now_ns: u64,
    ) -> NativeWakePlan {
        build_native_wake_plan(NativeWakePlanInputs {
            now_ns,
            cursor_response_deadline_ns: arbitration.wake_deadline_ns(now_ns),
            cursor_planning_deadline_ns: arbitration.planning_retry_wake_deadline_ns(now_ns),
            ..NativeWakePlanInputs::default()
        })
    }

    #[test]
    fn vrr_overlap_wake_participates_in_existing_deadline_arbitration() {
        let plan=build_native_wake_plan(NativeWakePlanInputs {
            now_ns:10,vrr_overlap_deadline_ns:Some(50),
            control_timeout_deadline_ns:Some(80),..Default::default()
        });
        assert_eq!(plan.deadline,Some(NativeDeadline {owner:NativeDeadlineOwner::VrrOverlap,at_ns:50}));
        let plan=build_native_wake_plan(NativeWakePlanInputs {
            now_ns:10,vrr_overlap_deadline_ns:Some(50),
            control_timeout_deadline_ns:Some(40),..Default::default()
        });
        assert_eq!(plan.deadline,Some(NativeDeadline {owner:NativeDeadlineOwner::ControlTimeout,at_ns:40}));
    }

    #[test]
    fn expired_visual_deadline_is_not_selected_for_worker_blocker() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 5_000_000,
            input_backlog: false,
            astrea_publication: false,
            commit_timing_planning: false,
            xwayland_continuation: false,
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(plan.deadline, None);
        assert_eq!(plan.continuation, NativeContinuationReasons::default());
    }

    #[test]
    fn output_configuration_deadline_participates_in_earliest_wake_selection() {
        let output_deadline = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 1_000_000_000,
            output_configuration_deadline_ns: Some(16_000_000_000),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            output_deadline.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::OutputConfiguration,
                at_ns: 16_000_000_000,
            })
        );

        let earlier = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 1_000_000_000,
            control_timeout_deadline_ns: Some(8_000_000_000),
            output_configuration_deadline_ns: Some(16_000_000_000),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            earlier.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::ControlTimeout,
                at_ns: 8_000_000_000,
            })
        );
    }

    #[test]
    fn hot_corner_dwell_wakes_the_runtime_without_input() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            hot_corner_deadline_ns: Some(80),
            keyboard_repeat_deadline_ns: Some(100),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::HotCorner,
                at_ns: 80,
            })
        );
        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.observe_plan(plan, 80, None, None);
        assert_eq!(
            metrics.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::HotCorner)],
            1
        );
    }

    #[test]
    fn keyboard_repeat_deadline_uses_shared_earliest_deadline_arbitration() {
        let repeat_first = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 0,
            primary_deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 100,
            }),
            keyboard_repeat_deadline_ns: Some(80),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            repeat_first.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::KeyboardRepeat,
                at_ns: 80,
            })
        );

        let presentation_first = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 0,
            primary_deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 80,
            }),
            keyboard_repeat_deadline_ns: Some(100),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            presentation_first.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 80,
            })
        );

        let control_first = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 0,
            control_timeout_deadline_ns: Some(100),
            keyboard_repeat_deadline_ns: Some(80),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            control_first.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::KeyboardRepeat,
                at_ns: 80,
            })
        );

        let reconsidered_presentation = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 80,
            primary_deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 100,
            }),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            reconsidered_presentation.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 100,
            })
        );
    }

    #[test]
    fn keyboard_repeat_deadlines_are_counted_in_wake_authority_metrics() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 80,
            keyboard_repeat_deadline_ns: Some(80),
            ..NativeWakePlanInputs::default()
        });
        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.observe_plan(plan, 80, None, None);
        let index = deadline_owner_index(NativeDeadlineOwner::KeyboardRepeat);

        assert_eq!(metrics.deadline_owner_keyboard_repeat, 1);
        assert_eq!(metrics.past_deadline_arms_by_owner[index], 1);
        assert_eq!(metrics.stale_deadline_arms_by_owner[index], 0);
    }

    #[test]
    fn future_ready_frame_owns_submit_boundary_deadline() {
        let (action, scheduler_deadline) = ready_frame_observation(4_999_999);
        assert_eq!(action, SchedulerDecision::WaitForRefresh);
        let requirement = scheduler_wake_requirement_for_action(
            action,
            scheduler_deadline,
            NativePageflipTimeoutOwner::MainThread,
        );

        assert_eq!(
            requirement,
            NativeSchedulerWakeRequirement::Deadline(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 5_000_000,
            })
        );
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: requirement,
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            plan.deadline.map(|deadline| deadline.at_ns),
            Some(5_000_000)
        );
        assert!(
            !plan
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
        );
    }

    #[test]
    fn actionable_ready_frame_owns_immediate_presentation_continuation() {
        let (action, scheduler_deadline) = ready_frame_observation(5_000_001);
        assert_eq!(action, SchedulerDecision::SubmitReady);
        assert_eq!(scheduler_deadline, None);
        let requirement = scheduler_wake_requirement_for_action(
            action,
            scheduler_deadline,
            NativePageflipTimeoutOwner::MainThread,
        );

        assert_eq!(
            requirement,
            NativeSchedulerWakeRequirement::ImmediatePresentation { action }
        );
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: requirement,
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(plan.deadline, None);
        assert!(
            plan.continuation
                .contains(NativeContinuationReason::FrameScheduler)
        );
    }

    #[test]
    fn ready_frame_boundary_transition_retains_a_runtime_wake_owner() {
        let (first_action, first_deadline) = ready_frame_observation(4_999_999);
        let first_requirement = scheduler_wake_requirement_for_action(
            first_action,
            first_deadline,
            NativePageflipTimeoutOwner::MainThread,
        );
        let (second_action, second_deadline) = ready_frame_observation(5_000_001);
        let second_requirement = scheduler_wake_requirement_for_action(
            second_action,
            second_deadline,
            NativePageflipTimeoutOwner::MainThread,
        );
        let first = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: first_requirement,
            ..NativeWakePlanInputs::default()
        });
        let second = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: second_requirement,
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            first.deadline.map(|deadline| deadline.at_ns),
            Some(5_000_000)
        );
        assert_eq!(second.deadline, None);
        assert!(
            second
                .continuation
                .contains(NativeContinuationReason::FrameScheduler)
        );
    }

    #[test]
    fn lane_blocked_ready_frame_does_not_request_scheduler_continuation() {
        let guarded = apply_atomic_commit_lane_guard(SchedulerDecision::SubmitReady, true, false);
        assert_eq!(guarded, SchedulerDecision::WaitForPageFlip);
        assert_eq!(
            scheduler_wake_requirement_for_action(
                guarded,
                None,
                NativePageflipTimeoutOwner::MainThread,
            ),
            NativeSchedulerWakeRequirement::None
        );
    }

    #[test]
    fn worker_queue_wait_does_not_request_scheduler_continuation() {
        assert_eq!(
            scheduler_wake_requirement_for_action(
                SchedulerDecision::WaitForWorkerQueue,
                None,
                NativePageflipTimeoutOwner::KmsWorker,
            ),
            NativeSchedulerWakeRequirement::None
        );
    }

    #[test]
    fn future_refresh_deadline_is_selected_with_owner() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 4_000_000,
            primary_deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::FrameScheduler,
                at_ns: 5_000_000,
            }),
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::FrameScheduler,
                at_ns: 5_000_000,
            })
        );
    }

    #[test]
    fn consumed_xwayland_deadline_is_not_rearmed_at_the_wake_plan_boundary() {
        let deadline_ns: u64 = 100_000;
        let initial = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: deadline_ns.saturating_sub(1),
            xwayland_timeout_deadline_ns: Some(deadline_ns),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            initial.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::XwaylandTimeout,
                at_ns: deadline_ns,
            })
        );

        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.observe_plan(initial, deadline_ns.saturating_sub(1), None, None);
        let consumed = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: deadline_ns,
            xwayland_timeout_deadline_ns: None,
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(consumed.deadline, None);
        metrics.observe_plan(consumed, deadline_ns, Some(deadline_ns), Some(deadline_ns));

        assert_eq!(
            metrics.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::XwaylandTimeout)],
            0
        );
        assert_eq!(
            metrics.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::XwaylandTimeout)],
            0
        );
    }

    #[test]
    fn input_backlog_is_continuation_not_now_deadline() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10_000_000,
            input_backlog: true,
            ..NativeWakePlanInputs::default()
        });

        assert!(
            plan.continuation
                .contains(NativeContinuationReason::InputBacklog)
        );
        assert_ne!(
            plan.deadline.map(|deadline| deadline.at_ns),
            Some(10_000_000)
        );
    }

    #[test]
    fn frame_scheduler_continuation_is_counted_in_wake_authority_summary() {
        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.note_continuation(NativeContinuationReason::FrameScheduler);
        let event_loop = NativeEventLoop::new().unwrap();

        assert_eq!(metrics.frame_scheduler_continuations, 1);
        assert!(
            metrics
                .summary_line(&event_loop)
                .contains("frame_scheduler_continuations=1")
        );
    }

    #[test]
    fn all_immediate_reasons_are_coalesced_without_a_timer() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            input_backlog: true,
            astrea_publication: true,
            commit_timing_planning: true,
            xwayland_continuation: true,
            ..NativeWakePlanInputs::default()
        });

        assert!(
            plan.continuation
                .contains(NativeContinuationReason::InputBacklog)
        );
        assert!(
            plan.continuation
                .contains(NativeContinuationReason::AstreaPublication)
        );
        assert!(
            plan.continuation
                .contains(NativeContinuationReason::CommitTimingPlanning)
        );
        assert!(
            plan.continuation
                .contains(NativeContinuationReason::XwaylandContinuation)
        );
        assert_eq!(plan.deadline, None);
    }

    #[test]
    fn visual_scene_debt_owns_a_one_shot_continuation_when_no_deadline_exists() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scene_visual_debt_continuation: true,
            ..NativeWakePlanInputs::default()
        });
        assert!(
            plan.continuation
                .contains(NativeContinuationReason::SceneVisualDebt)
        );
        assert_eq!(plan.deadline, None);

        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.note_continuation(NativeContinuationReason::SceneVisualDebt);
        assert_eq!(metrics.scene_visual_debt_continuations, 1);
        assert_eq!(metrics.scene_visual_debt_without_wake_owner, 0);
    }

    #[test]
    fn scheduler_wake_is_sufficient_owner_for_future_visual_debt() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            primary_deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 20_000,
            }),
            scene_visual_debt_continuation: false,
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 20_000,
            })
        );
        assert!(plan.continuation.is_empty());
    }

    #[test]
    fn future_cursor_response_deadline_is_selected_for_wake() {
        let mut arbitration = NativeCursorOutputArbitration::default();
        arbitration.request(1, 0, 200);

        assert_eq!(
            cursor_wake_plan(&arbitration, 100).deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::CursorResponse,
                at_ns: 200,
            })
        );
    }

    #[test]
    fn synchronous_cursor_physical_admission_has_its_own_exact_wake_owner() {
        let sync_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10_000,
            cursor_sync_admission_deadline_ns: Some(20_000),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            sync_plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::CursorSynchronousAdmission,
                at_ns: 20_000,
            })
        );

        let worker_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10_000,
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(worker_plan.deadline, None);
    }

    #[test]
    fn auto_cursor_without_an_opportunity_owns_a_future_planning_wake() {
        let mut arbitration = NativeCursorOutputArbitration::default();
        let scheduler = NativeFrameScheduler::new(165, 0);
        let retry_deadline_ns = scheduler.next_refresh_deadline_ns(1_000);

        crate::native_output::runtime::update_cursor_output_arbitration(
            &mut arbitration,
            crate::native_output::runtime::NativeCursorSchedulingPolicy::Auto,
            7,
            6,
            1_000,
            &scheduler,
            false,
            true,
            None,
        );

        let plan = cursor_wake_plan(&arbitration, 1_000);
        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::CursorPlanningRetry,
                at_ns: retry_deadline_ns,
            })
        );
    }

    #[test]
    fn repeated_cursor_planning_failures_rearm_only_future_timers() {
        let mut arbitration = NativeCursorOutputArbitration::default();
        let scheduler = NativeFrameScheduler::new(165, 0);
        let mut metrics = NativeWakeAuthorityMetrics::default();
        let mut now_ns = 1_000;

        for epoch in 1..=32 {
            crate::native_output::runtime::update_cursor_output_arbitration(
                &mut arbitration,
                crate::native_output::runtime::NativeCursorSchedulingPolicy::Auto,
                epoch,
                0,
                now_ns,
                &scheduler,
                false,
                true,
                None,
            );
            let plan = cursor_wake_plan(&arbitration, now_ns);
            let deadline = plan.deadline.expect("planning retry remains owned");

            assert_eq!(deadline.owner, NativeDeadlineOwner::CursorPlanningRetry);
            assert!(deadline.at_ns > now_ns);
            assert!(deadline.at_ns - now_ns <= 10_000_000);
            assert!(plan.continuation.is_empty());
            metrics.observe_plan(plan, now_ns, None, None);

            now_ns = deadline.at_ns;
            assert!(arbitration.due(now_ns));
            crate::native_output::runtime::update_cursor_output_arbitration(
                &mut arbitration,
                crate::native_output::runtime::NativeCursorSchedulingPolicy::Auto,
                epoch,
                0,
                now_ns,
                &scheduler,
                false,
                true,
                None,
            );
            assert!(!arbitration.due(now_ns));
            assert!(
                arbitration
                    .planning_retry_wake_deadline_ns(now_ns)
                    .is_some_and(|retry_at_ns| retry_at_ns > now_ns)
            );
        }

        assert_eq!(metrics.past_deadline_arms, 0);
        assert_eq!(metrics.stale_deadline_rearms, 0);
    }

    #[test]
    fn presentation_work_keeps_a_future_cursor_owner_in_the_cycle_tail_plan() {
        assert!(cycle_tail_requires_runtime_wake_plan(
            true, false, false, true
        ));
        assert!(!cycle_tail_requires_runtime_wake_plan(
            true, false, false, false
        ));
    }

    #[test]
    fn matured_cursor_debt_is_not_reinstalled_as_a_timer() {
        let mut arbitration = NativeCursorOutputArbitration::default();
        arbitration.request(1, 0, 100);
        let mut metrics = NativeWakeAuthorityMetrics::default();

        for _ in 0..128 {
            let plan = cursor_wake_plan(&arbitration, 100);
            metrics.observe_plan(plan, 100, None, None);
            assert!(arbitration.pending());
        }

        assert_eq!(metrics.runtime_timer_arms, 0);
        assert_eq!(metrics.past_deadline_arms, 0);
        assert_eq!(metrics.stale_deadline_rearms, 0);
    }

    #[test]
    fn stale_same_deadline_rearm_is_counted_without_clamping() {
        let plan = NativeWakePlan {
            deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 5,
            }),
            ..NativeWakePlan::default()
        };
        let mut metrics = NativeWakeAuthorityMetrics::default();

        metrics.observe_plan(plan, 5, None, Some(5));

        assert_eq!(metrics.stale_deadline_rearms, 1);
        assert_eq!(metrics.past_deadline_arms, 1);
    }

    #[test]
    fn stale_and_past_deadline_arms_are_attributed_to_their_owner() {
        let plan = NativeWakePlan {
            deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::CursorResponse,
                at_ns: 5,
            }),
            ..NativeWakePlan::default()
        };
        let mut metrics = NativeWakeAuthorityMetrics::default();

        metrics.observe_plan(plan, 5, None, Some(5));

        assert_eq!(
            metrics.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorResponse)],
            1
        );
        assert_eq!(
            metrics.past_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::CursorResponse)],
            1
        );
        assert_eq!(
            metrics.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::PresentationTarget)],
            0
        );
    }

    #[test]
    fn real_timer_wake_preserves_fired_identity_for_the_next_plan() {
        let mut event_loop = NativeEventLoop::new().unwrap();
        let fired_at_ns = oblivion_one::native::event_loop::monotonic_now_ns().unwrap();
        event_loop.arm_deadline(Some(fired_at_ns)).unwrap();
        let wakeup = event_loop.wait().unwrap();
        assert!(wakeup.reasons.timer());
        assert_eq!(event_loop.armed_deadline_ns(), None);
        assert_eq!(event_loop.fired_deadline_ns(), Some(fired_at_ns));

        let same_expired_plan = NativeWakePlan {
            deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: fired_at_ns,
            }),
            ..NativeWakePlan::default()
        };
        let mut metrics = NativeWakeAuthorityMetrics::default();
        let now_ns = fired_at_ns.saturating_add(1);
        metrics.observe_plan_after_wake(same_expired_plan, now_ns, &mut event_loop);
        assert_eq!(event_loop.fired_deadline_ns(), None);
        event_loop
            .arm_deadline(same_expired_plan.deadline.map(|deadline| deadline.at_ns))
            .unwrap();

        assert_eq!(metrics.stale_deadline_rearms, 1);

        let future_plan = NativeWakePlan {
            deadline: Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: now_ns.saturating_add(1_000_000),
            }),
            ..NativeWakePlan::default()
        };
        metrics.observe_plan_after_wake(future_plan, now_ns, &mut event_loop);
        assert_eq!(metrics.stale_deadline_rearms, 1);
    }

    #[test]
    fn worker_transport_has_exclusive_pageflip_timeout_authority() {
        let owner = NativePageflipTimeoutOwner::from(KmsCommitWorkerTransport::Worker);
        let scheduler_watchdog = Some(SchedulerWakeDeadline {
            kind: SchedulerWakeDeadlineKind::PageFlipWatchdog,
            at_ns: 2_000,
        });

        assert_eq!(
            scheduler_deadline_for_timeout_owner(scheduler_watchdog, owner,),
            None
        );
        assert_eq!(
            atomic_commit_watchdog_deadline_for_timeout_owner(Some(1_000), owner,),
            None
        );

        let plan =
            build_native_wake_plan(NativeWakePlanInputs {
                scheduler_wake_requirement: scheduler_deadline_for_timeout_owner(
                    scheduler_watchdog,
                    owner,
                )
                .map(NativeSchedulerWakeRequirement::Deadline)
                .unwrap_or_default(),
                atomic_commit_watchdog_deadline_ns:
                    atomic_commit_watchdog_deadline_for_timeout_owner(Some(1_000), owner),
                explicit_sync_fallback_deadline_ns: Some(3_000),
                ..NativeWakePlanInputs::default()
            });
        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::ExplicitSyncFallback,
                at_ns: 3_000,
            })
        );
    }

    #[test]
    fn synchronous_transport_keeps_pageflip_watchdog_authority() {
        let owner = NativePageflipTimeoutOwner::from(KmsCommitWorkerTransport::Synchronous);
        let scheduler_watchdog = scheduler_deadline_for_timeout_owner(
            Some(SchedulerWakeDeadline {
                kind: SchedulerWakeDeadlineKind::PageFlipWatchdog,
                at_ns: 2_000,
            }),
            owner,
        );

        assert_eq!(
            scheduler_watchdog,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::FrameScheduler,
                at_ns: 2_000,
            })
        );
        assert_eq!(
            atomic_commit_watchdog_deadline_for_timeout_owner(Some(1_000), owner,),
            Some(1_000)
        );

        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: scheduler_watchdog
                .map(NativeSchedulerWakeRequirement::Deadline)
                .unwrap_or_default(),
            atomic_commit_watchdog_deadline_ns: Some(1_000),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::AtomicCommitWatchdog,
                at_ns: 1_000,
            })
        );
    }

    #[test]
    fn worker_transport_preserves_non_pageflip_scheduler_deadlines() {
        let owner = NativePageflipTimeoutOwner::from(KmsCommitWorkerTransport::Worker);
        assert_eq!(
            scheduler_deadline_for_timeout_owner(
                Some(SchedulerWakeDeadline {
                    kind: SchedulerWakeDeadlineKind::RenderStart,
                    at_ns: 2_000,
                }),
                owner,
            ),
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 2_000,
            })
        );
    }

    #[test]
    fn future_scratch_deadline_joins_the_shared_earliest_deadline_arbitration() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            scratch_maintenance_deadline_ns: Some(50),
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::ScratchMaintenance,
                at_ns: 50,
            })
        );
    }

    #[test]
    fn cursor_animation_deadline_arms_the_runtime_timer_when_it_is_earliest() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            scratch_maintenance_deadline_ns: Some(80),
            cursor_animation_deadline_ns: Some(40),
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::CursorAnimation,
                at_ns: 40,
            })
        );
    }

    #[test]
    fn earlier_frame_deadline_wins_over_later_scratch_maintenance() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: NativeSchedulerWakeRequirement::Deadline(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 40,
            }),
            scratch_maintenance_deadline_ns: Some(50),
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 40,
            })
        );
    }

    #[test]
    fn earlier_scratch_deadline_wins_over_later_presentation_deadline() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: NativeSchedulerWakeRequirement::Deadline(NativeDeadline {
                owner: NativeDeadlineOwner::PresentationTarget,
                at_ns: 60,
            }),
            scratch_maintenance_deadline_ns: Some(50),
            ..NativeWakePlanInputs::default()
        });

        assert_eq!(
            plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::ScratchMaintenance,
                at_ns: 50,
            })
        );
    }

    #[test]
    fn scratch_maintenance_has_an_independent_wake_authority_metric() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            scratch_maintenance_deadline_ns: Some(50),
            ..NativeWakePlanInputs::default()
        });
        let mut metrics = NativeWakeAuthorityMetrics::default();
        metrics.observe_plan(plan, 10, None, None);

        assert_eq!(metrics.deadline_owner_scratch_maintenance, 1);
        assert_eq!(
            metrics.stale_deadline_arms_by_owner
                [deadline_owner_index(NativeDeadlineOwner::ScratchMaintenance)],
            0
        );
        assert!(
            metrics
                .summary_line(&NativeEventLoop::new().unwrap())
                .contains("deadline_owner_scratch_maintenance=1")
        );
    }

    #[test]
    fn no_scratch_deadline_arms_no_scratch_timer() {
        let plan = build_native_wake_plan(NativeWakePlanInputs::default());
        assert_eq!(plan.deadline, None);
    }

    #[test]
    fn due_scratch_deadline_is_removed_or_replaced_after_one_maintenance_opportunity() {
        let due_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 100,
            scratch_maintenance_deadline_ns: Some(100),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(
            due_plan.deadline,
            Some(NativeDeadline {
                owner: NativeDeadlineOwner::ScratchMaintenance,
                at_ns: 100,
            })
        );

        let converged_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 101,
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(converged_plan.deadline, None);

        let continued_plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 101,
            scratch_maintenance_deadline_ns: Some(101 + 5_000_000),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(continued_plan.deadline.unwrap().at_ns, 5_000_101);
    }

    #[test]
    fn immediate_frame_scheduler_work_remains_a_continuation_ahead_of_maintenance() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            scheduler_wake_requirement: NativeSchedulerWakeRequirement::ImmediatePresentation {
                action: SchedulerDecision::Render,
            },
            scratch_maintenance_deadline_ns: Some(100),
            ..NativeWakePlanInputs::default()
        });

        assert!(
            plan.continuation
                .contains(NativeContinuationReason::FrameScheduler)
        );
        assert_eq!(
            plan.deadline.map(|deadline| deadline.owner),
            Some(NativeDeadlineOwner::ScratchMaintenance)
        );
    }
}

#[cfg(test)]
#[test]
fn wallpaper_deadline_participates_in_existing_timer_arbitration() {
    let plan = build_native_wake_plan(NativeWakePlanInputs {
        now_ns: 10,
        wallpaper_deadline_ns: Some(50),
        cursor_animation_deadline_ns: Some(80),
        ..NativeWakePlanInputs::default()
    });
    assert_eq!(
        plan.deadline,
        Some(NativeDeadline {
            owner: NativeDeadlineOwner::Wallpaper,
            at_ns: 50
        })
    );
    let plan = build_native_wake_plan(NativeWakePlanInputs {
        now_ns: 10,
        wallpaper_deadline_ns: None,
        cursor_animation_deadline_ns: Some(80),
        ..NativeWakePlanInputs::default()
    });
    assert_eq!(
        plan.deadline,
        Some(NativeDeadline {
            owner: NativeDeadlineOwner::CursorAnimation,
            at_ns: 80
        })
    );
}

#[cfg(test)]
mod night_shift_deadline_tests {
    use super::*;
    #[test]
    fn night_shift_wakes_idle_greeter_without_displacing_earlier_deadline() {
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            night_shift_deadline_ns: Some(90),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(plan.deadline, Some(NativeDeadline { owner: NativeDeadlineOwner::NightShift, at_ns: 90 }));
        let plan = build_native_wake_plan(NativeWakePlanInputs {
            now_ns: 10,
            night_shift_deadline_ns: Some(90),
            primary_deadline: Some(NativeDeadline { owner: NativeDeadlineOwner::SecurityRestart, at_ns: 50 }),
            ..NativeWakePlanInputs::default()
        });
        assert_eq!(plan.deadline, Some(NativeDeadline { owner: NativeDeadlineOwner::SecurityRestart, at_ns: 50 }));
    }
}
